# Matches boss_jobs::credentials::credential_fingerprint. Hash only minted,
# high-entropy credentials, and pass the exact value bytes to the digest.
fingerprint() {
    local digest
    digest="$(printf '%s' "$1" | sha256sum)" || return
    printf 'sha256:%s' "${digest:0:12}"
}
