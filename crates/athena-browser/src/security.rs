use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Url;

use crate::BrowserError;

/// Returns `true` iff `raw` parses as `http://` or `https://` pointing to loopback.
pub fn is_localhost_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    is_loopback_host(host)
}

fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback(),
        Err(_) => false,
    }
}

fn is_private_or_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            v4 == Ipv4Addr::UNSPECIFIED
                || v4.is_link_local() // 169.254.0.0/16 incl. cloud metadata 169.254.169.254
                || oct[0] == 10 // 10.0.0.0/8
                || (oct[0] == 172 && (16..=31).contains(&oct[1])) // 172.16.0.0/12
                || (oct[0] == 192 && oct[1] == 168) // 192.168.0.0/16
                || (oct[0] == 100 && (64..=127).contains(&oct[1])) // CGNAT
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_or_metadata_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            v6 == Ipv6Addr::UNSPECIFIED
                || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || v6.is_multicast()
        }
    }
}

/// Validates a URL against SSRF rules for `web_fetch` and `browser_open`.
/// Allows `http`/`https` public hosts, loopback (`localhost`/`127.0.0.1`/`::1`),
/// and explicitly allowlisted hosts. Rejects `file://`, `ftp://`, `chrome://`,
/// and private/link-local/metadata IPs.
pub fn validate_fetch_url(raw: &str, allowlist_hosts: &[String]) -> Result<Url, BrowserError> {
    let url = Url::parse(raw.trim())
        .map_err(|e| BrowserError::BlockedUrl(format!("invalid URL `{raw}`: {e}")))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(BrowserError::BlockedUrl(format!(
                "blocked URL scheme `{other}://` (only http/https allowed)"
            )));
        }
    }
    let Some(host) = url.host_str() else {
        return Err(BrowserError::BlockedUrl(format!("URL `{raw}` has no host")));
    };
    let clean_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();

    // Explicitly allowed: loopback and user allowlist.
    if is_loopback_host(&clean_host)
        || allowlist_hosts
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case(&clean_host))
    {
        return Ok(url);
    }

    // Block metadata hostnames.
    if clean_host == "metadata.google.internal" || clean_host == "metadata" {
        return Err(BrowserError::BlockedUrl(format!(
            "blocked cloud metadata host `{clean_host}`"
        )));
    }

    if let Ok(ip) = clean_host.parse::<IpAddr>()
        && is_private_or_metadata_ip(ip)
    {
        return Err(BrowserError::BlockedUrl(format!(
            "blocked private/metadata IP `{ip}` (add to [browser] allowlist_hosts if intended)"
        )));
    }

    Ok(url)
}

/// Frames untrusted external or browser content so the LLM treats it strictly as data.
pub fn wrap_untrusted_web_content(source_url: &str, body: &str) -> String {
    let safe_source = source_url.replace('"', "%22").replace('\n', " ");
    format!("<untrusted_web_content source=\"{safe_source}\">\n{body}\n</untrusted_web_content>")
}
