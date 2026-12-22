//! Mozilla's certificates, which come with the program. They are for a Linux system that has none of its own, as small
//! containers do. Any other system decides for itself whom to trust.

use anthropic::ClientBuilder;
use anthropic::error::ConfigError;
use anthropic::transport::ReqwestClient;
use anthropic::transport::reqwest::Certificate;

pub fn bring(builder: ClientBuilder) -> Result<ClientBuilder, ConfigError> {
    Ok(builder.http_client(ReqwestClient::configure(|http| http.tls_certs_merge(all()))?))
}

pub fn all() -> impl Iterator<Item = Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().filter_map(|c| Certificate::from_der(c).ok())
}
