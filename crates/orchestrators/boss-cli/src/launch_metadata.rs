//! The CLI's existing authenticated registry and named native metadata reader.
#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "The source-only managed broker has no production caller"
    )
)]

use async_trait::async_trait;
use boss_dispatcher_handlers::{
    launch_job,
    launch_metadata::{CacheError, Metadata, Observation, Query, Resource, observe_response},
};
use serde_json::Value;

enum MetadataRequest {
    Registry(crate::machine_http::MachineRequest),
    Native(reqwest::RequestBuilder),
}
impl From<reqwest::RequestBuilder> for MetadataRequest {
    fn from(request: reqwest::RequestBuilder) -> Self {
        Self::Native(request)
    }
}
async fn observed_request(request: impl Into<MetadataRequest>) -> Observation {
    let timeout = std::time::Duration::from_secs(15);
    let result = match request.into() {
        MetadataRequest::Registry(request) => request.timeout(timeout).send().await,
        MetadataRequest::Native(request) => request
            .timeout(timeout)
            .send()
            .await
            .map_err(anyhow::Error::from),
    };
    observe_response(result).await
}

/// Clients and endpoints are bound by trusted broker installation. Native
/// reads never use the ordinary controller Exec/journal transport.
pub(crate) struct HttpMetadata {
    jobs: crate::machine_http::MachineClient,
    native: reqwest::Client,
    jobs_base: reqwest::Url,
    native_base: reqwest::Url,
    actor: String,
}
impl HttpMetadata {
    pub(crate) fn new(
        jobs: crate::machine_http::MachineClient,
        jobs_base: reqwest::Url,
        native_base: reqwest::Url,
        native_builder: reqwest::ClientBuilder,
        actor: String,
    ) -> Result<Self, CacheError> {
        for base in [&jobs_base, &native_base] {
            if !matches!(base.scheme(), "http" | "https")
                || base.host_str().is_none()
                || !base.username().is_empty()
                || base.password().is_some()
                || base.query().is_some()
                || base.fragment().is_some()
                || base.path() != "/"
            {
                return Err(CacheError::InvalidBinding);
            }
        }
        if native_base.scheme() != "https" || actor.trim().is_empty() {
            return Err(CacheError::InvalidBinding);
        }
        Ok(Self {
            jobs,
            jobs_base,
            native_base,
            actor,
            native: native_builder
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|_| CacheError::Unavailable)?,
        })
    }
    fn registry_request(&self, path: &str) -> Result<MetadataRequest, CacheError> {
        let url = self
            .jobs_base
            .join(path)
            .map_err(|_| CacheError::InvalidBinding)?;
        Ok(MetadataRequest::Registry(
            self.jobs
                .get(url.as_str())
                .header("x-boss-user", crate::identity::header(&self.actor)),
        ))
    }
    fn native_request(
        &self,
        resource: Resource,
        name: &str,
    ) -> Result<MetadataRequest, CacheError> {
        if !launch_job::is_name(name)
            || resource == Resource::ControllerAccount && name != "dev-session"
            || resource == Resource::CollectorAccount && name != "boss-managed-cache-collector"
        {
            return Err(CacheError::InvalidBinding);
        }
        let (version, plural) = match resource {
            Resource::Job | Resource::StoppedJob => ("/apis/batch/v1", "jobs"),
            Resource::Pod | Resource::StoppedPod => ("/api/v1", "pods"),
            Resource::Workspace => ("/api/v1", "persistentvolumeclaims"),
            Resource::ControllerAccount | Resource::CollectorAccount => {
                ("/api/v1", "serviceaccounts")
            }
        };
        let url = self
            .native_base
            .join(&format!(
                "{version}/namespaces/{}/{plural}/{name}",
                launch_job::NAMESPACE
            ))
            .map_err(|_| CacheError::InvalidBinding)?;
        Ok(MetadataRequest::Native(self.native.get(url)))
    }
}
#[async_trait]
impl Metadata for HttpMetadata {
    async fn run(&self, run: uuid::Uuid) -> Result<Value, CacheError> {
        self.observe(Query::Run(run)).await.result
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        self.observe(Query::Credential(id.into())).await.result
    }
    async fn native(&self, r: Resource, name: &str) -> Result<Value, CacheError> {
        self.observe(Query::Native(r, name.into())).await.result
    }
    async fn observe(&self, query: Query) -> Observation {
        let request = match &query {
            Query::Run(run) if !run.is_nil() => self.registry_request(&format!("/api/jobs/{run}")),
            Query::Credential(id) if launch_job::is_name(id) => {
                self.registry_request(&format!("/api/credentials/{id}"))
            }
            Query::Native(resource, name) => self.native_request(*resource, name),
            _ => Err(CacheError::InvalidBinding),
        };
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                return Observation::not_requested(error);
            }
        };
        let mut observed = observed_request(request).await;
        if let Query::Native(resource, name) = query
            && matches!(resource, Resource::StoppedJob | Resource::StoppedPod)
        {
            observed.check_absence(
                &name,
                if resource == Resource::StoppedJob {
                    "jobs"
                } else {
                    "pods"
                },
            );
        }
        observed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn http_metadata_uses_only_exact_named_gets_and_refuses_redirect_or_bad_json()
    -> anyhow::Result<()> {
        use axum::{Router, http::Uri, routing::get};
        let seen = Arc::new(Mutex::new(Vec::new()));
        let copy = seen.clone();
        let app = Router::new().fallback(get(move |uri: Uri| {
            let copy = copy.clone();
            async move {
                copy.lock().unwrap().push(uri.path().to_string());
                if uri.path().ends_with("/redirect") {
                    (
                        axum::http::StatusCode::FOUND,
                        [("location", "/private")],
                        "{}",
                    )
                        .into_response()
                } else if uri.path().ends_with("/bad") {
                    "{} {}".into_response()
                } else if uri.path().ends_with("/oversized") {
                    format!(
                        "{{\"synthetic-private-marker\":\"{}\"}}",
                        "x".repeat(256 * 1024)
                    )
                    .into_response()
                } else {
                    axum::Json(json!({"native":"metadata"})).into_response()
                }
            }
        }));
        use axum::response::IntoResponse;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = HttpMetadata {
            jobs: crate::sor_client::machine_client()?,
            native: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .unwrap(),
            jobs_base: base.parse().unwrap(),
            native_base: base.parse().unwrap(),
            actor: "fixture-broker".into(),
        };
        assert_eq!(
            http.native(Resource::Pod, "exact-pod").await.unwrap(),
            json!({"native":"metadata"})
        );
        http.run(uuid::Uuid::from_u128(1)).await.unwrap();
        http.credential("managed-login").await.unwrap();
        http.native(Resource::CollectorAccount, "boss-managed-cache-collector")
            .await
            .unwrap();
        assert!(
            http.native(Resource::CollectorAccount, "default")
                .await
                .is_err()
        );
        assert!(http.native(Resource::Pod, "../private").await.is_err());
        assert!(http.native(Resource::Pod, "redirect").await.is_err());
        assert!(http.native(Resource::Pod, "bad").await.is_err());
        assert!(matches!(
            http.native(Resource::Pod, "oversized").await,
            Err(CacheError::Unavailable)
        ));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "/api/v1/namespaces/boss-dev/pods/exact-pod",
                "/api/jobs/00000000-0000-0000-0000-000000000001",
                "/api/credentials/managed-login",
                "/api/v1/namespaces/boss-dev/serviceaccounts/boss-managed-cache-collector",
                "/api/v1/namespaces/boss-dev/pods/redirect",
                "/api/v1/namespaces/boss-dev/pods/bad",
                "/api/v1/namespaces/boss-dev/pods/oversized"
            ]
        );
        server.abort();
        Ok(())
    }
    #[test]
    fn native_http_configuration_requires_protected_https_endpoint() -> anyhow::Result<()> {
        assert!(
            HttpMetadata::new(
                crate::sor_client::machine_client()?,
                "http://jobs.invalid/".parse().unwrap(),
                "https://cluster.invalid/".parse().unwrap(),
                reqwest::Client::builder(),
                "broker".into()
            )
            .is_ok()
        );
        for target in [
            "http://cluster.invalid/",
            "https://user:password@cluster.invalid/",
            "https://cluster.invalid/?endpoint=other",
            "https://cluster.invalid/arbitrary",
        ] {
            assert!(
                HttpMetadata::new(
                    crate::sor_client::machine_client()?,
                    "http://jobs.invalid/".parse().unwrap(),
                    target.parse().unwrap(),
                    reqwest::Client::builder(),
                    "broker".into()
                )
                .is_err()
            );
        }
        Ok(())
    }
}
