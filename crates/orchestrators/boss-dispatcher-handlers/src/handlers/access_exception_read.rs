//! What the gateway serves at an address to a caller with no session,
//! read from inside the cluster, behind the edge (design a85730d5 Q1,
//! David 2026-12-30; backlog 4b42e9ec part 2). [`super::access_exception`]
//! puts the answer in the plan David signs.
//!
//! IT READS AND NEVER WRITES.
//!
//! THE CLIENT IS BARE, and is built here for that reason. The dispatcher's
//! own clients carry an actor header and the machine token, so through one
//! of them a page that asks for a sign-in would answer 200, and the plan
//! would say it was public.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use super::access_exception::{Address, Gateway, Served};

/// The most body one read takes. A page opened to everyone is a small file.
pub const BODY_MAX: usize = 1 << 20;

const READ_LIMIT: Duration = Duration::from_secs(10);

/// One path of one host, asked as a stranger would ask it.
#[async_trait]
pub trait Unsigned: Send + Sync {
    /// The answer as it came: a redirect is its own status, never the page
    /// it points to. An answer that does not come whole is an error.
    async fn read(&self, host: &str, path: &str) -> Result<Served, String>;
}

/// Both answers a plan needs, or why there are none.
pub async fn read_gateway(unsigned: &dyn Unsigned, address: &Address) -> Result<Gateway, String> {
    let beneath = address.beneath();
    let (at, beneath) = tokio::try_join!(
        unsigned.read(address.host(), address.path()),
        unsigned.read(address.host(), &beneath),
    )?;
    Ok(Gateway { at, beneath })
}

/// This instance's own gateway, asked by its in-cluster address with the
/// public host in the `Host` header, as the tunnel asks it.
pub struct GatewayRead {
    client: reqwest::Client,
    base: String,
    hosts: BTreeSet<String>,
}

impl GatewayRead {
    /// `hosts` are the public hostnames THIS gateway answers. Another
    /// instance has another gateway, and this one would still answer for
    /// it, with a page that is not the one the edge would serve.
    pub fn new(
        base: impl Into<String>,
        hosts: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(READ_LIMIT)
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            client,
            base: base.into().trim_end_matches('/').to_string(),
            hosts: hosts.into_iter().collect(),
        })
    }
}

#[async_trait]
impl Unsigned for GatewayRead {
    async fn read(&self, host: &str, path: &str) -> Result<Served, String> {
        if !self.hosts.contains(host) {
            return Err(format!("{host} is not a host of the gateway asked here"));
        }
        let asked = format!("GET {path} of {host}");
        let mut answer = self
            .client
            .get(format!("{}{path}", self.base))
            .header(reqwest::header::HOST, host)
            .send()
            .await
            .map_err(|e| format!("{asked}: {e}"))?;
        let status = answer.status().as_u16();
        let mut digest = Sha256::new();
        let mut held = 0;
        while let Some(chunk) = answer
            .chunk()
            .await
            .map_err(|e| format!("{asked}: the body broke off: {e}"))?
        {
            held += chunk.len();
            if held > BODY_MAX {
                return Err(format!("{asked}: the body is over {BODY_MAX} bytes"));
            }
            digest.update(&chunk);
        }
        Ok(Served {
            status,
            body_sha256: hex::encode(digest.finalize()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::{HeaderMap, StatusCode, Uri};
    use axum::response::{IntoResponse, Redirect, Response};

    const HOST: &str = "boss.example.dev";
    /// `printf hello | sha256sum`
    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    /// A gateway that answers 418 to a request a stranger would not send.
    async fn answer(uri: Uri, headers: HeaderMap) -> Response {
        let strange = headers
            .keys()
            .any(|k| !matches!(k.as_str(), "host" | "accept"));
        if strange || headers.get("host").is_none_or(|h| h != HOST) {
            return (StatusCode::IM_A_TEAPOT, format!("{headers:?}")).into_response();
        }
        match uri.path() {
            "/names" => "hello".into_response(),
            "/moved" => Redirect::temporary("/names").into_response(),
            "/full" => vec![b'x'; BODY_MAX].into_response(),
            "/over" => vec![b'x'; BODY_MAX + 1].into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    async fn gateway() -> GatewayRead {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(answer))
                .await
                .unwrap()
        });
        GatewayRead::new(base, [HOST.to_string()]).unwrap()
    }

    #[tokio::test]
    async fn a_plan_is_given_both_answers_as_a_stranger_reads_them() {
        let address = Address::parse("boss.example.dev/names").unwrap();
        let read = read_gateway(&gateway().await, &address).await.unwrap();
        assert_eq!((read.at.status, read.at.body_sha256.as_str()), (200, HELLO));
        assert_eq!(read.beneath.status, 401);
    }

    #[tokio::test]
    async fn a_redirect_is_its_own_status() {
        let read = gateway().await.read(HOST, "/moved").await.unwrap();
        assert_eq!(read.status, 307);
        assert_ne!(read.body_sha256, HELLO);
    }

    #[tokio::test]
    async fn an_answer_that_is_not_whole_or_not_ours_is_no_answer() {
        let up = gateway().await;
        assert_eq!(up.read(HOST, "/full").await.unwrap().status, 200);
        let over = up.read(HOST, "/over").await.unwrap_err();
        assert!(over.contains("over 1048576 bytes"), "{over}");
        let other = up.read("play.example.dev", "/names").await.unwrap_err();
        assert!(other.contains("not a host of the gateway"), "{other}");

        let dark = boss_testing::dark_port();
        let down = GatewayRead::new(dark.base.clone(), [HOST.to_string()]).unwrap();
        let address = Address::parse("boss.example.dev/names").unwrap();
        assert!(read_gateway(&down, &address).await.is_err());
    }
}
