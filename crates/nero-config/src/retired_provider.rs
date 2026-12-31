//! Deny sentinels for the retired reference inference service. The service
//! is not a supported Nero integration, including via stale custom routes.
pub fn retired_provider_name(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("nous")
}

pub fn retired_provider_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint.trim())
        .ok()
        .and_then(|url| url.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()))
        .is_some_and(|host| {
            ["nousresearch.com", "nous.hermes.dev", "nous.nero.dev"]
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_service_rejected_by_exact_host_and_subdomain() {
        assert!(retired_provider_name(" NoUs "));
        assert!(!retired_provider_name("openai"));
        assert!(retired_provider_endpoint("https://inference-api.nousresearch.com/v1"));
        assert!(retired_provider_endpoint("https://inference.nous.hermes.dev/v1"));
        assert!(retired_provider_endpoint("https://a.nousresearch.com./v1"));
        assert!(!retired_provider_endpoint("http://127.0.0.1:11434/v1"));
        assert!(!retired_provider_endpoint("https://independent.example/v1"));
        assert!(!retired_provider_endpoint("https://nousresearch.com.example/v1"));
    }
}
