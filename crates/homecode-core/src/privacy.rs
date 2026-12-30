//! Local-first privacy policy checks shared by inference and network tools.

use url::{Host, Url};

use crate::config::PrivacyConfig;

/// Returns true when `raw` is an HTTP(S) URL whose host resolves locally
/// without a network lookup: `localhost`, `127.0.0.0/8`, or `::1`.
pub fn is_loopback_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

pub fn check_provider_url(
    privacy: &PrivacyConfig,
    provider_id: &str,
    base_url: &str,
) -> Result<(), String> {
    if privacy.allow_remote_providers || is_loopback_url(base_url) {
        return Ok(());
    }
    Err(format!(
        "Refusing non-loopback inference endpoint '{base_url}' for provider '{provider_id}': \
         local-first privacy policy requires a loopback endpoint. Set \
         privacy.allow_remote_providers=true in your global HomeCode config to opt in."
    ))
}

pub fn check_network_tool(privacy: &PrivacyConfig, tool_id: &str) -> Result<(), String> {
    if privacy.allow_network_tools {
        return Ok(());
    }
    Err(format!(
        "Tool '{tool_id}' is blocked by the local-first privacy policy. Set \
         privacy.allow_network_tools=true in your global HomeCode config to allow \
         outbound network access from tools."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_urls_are_local() {
        for url in [
            "http://127.0.0.1:11434/v1",
            "http://127.10.0.2:8080/v1",
            "http://localhost:8080/v1",
            "http://[::1]:8080/v1",
            "https://LOCALHOST/v1",
        ] {
            assert!(is_loopback_url(url), "{url} should be local");
        }
        for url in [
            "https://api.openai.com/v1",
            "http://192.168.1.10:8080/v1",
            "http://localhost.example.com/v1",
            "http://0.0.0.0:8080/v1",
            "file:///tmp/model",
            "not a url",
        ] {
            assert!(!is_loopback_url(url), "{url} should not be local");
        }
    }

    #[test]
    fn remote_providers_and_network_tools_require_opt_in() {
        let private = PrivacyConfig::default();
        assert!(check_provider_url(&private, "llama", "http://127.0.0.1:8080/v1").is_ok());
        let err = check_provider_url(&private, "openai", "https://api.openai.com/v1")
            .expect_err("remote provider must be blocked by default");
        assert!(err.contains("allow_remote_providers"), "{err}");

        let allow = PrivacyConfig {
            allow_remote_providers: true,
            allow_network_tools: true,
            allow_external_integrations: false,
        };
        assert!(check_provider_url(&allow, "openai", "https://api.openai.com/v1").is_ok());
        assert!(check_network_tool(&allow, "webfetch").is_ok());

        let err =
            check_network_tool(&private, "webfetch").expect_err("network tools off by default");
        assert!(err.contains("allow_network_tools"), "{err}");
    }
}
