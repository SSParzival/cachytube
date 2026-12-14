use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;
use serde_json::Value;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use ureq::config::{ConfigBuilder, IpFamily};
use ureq::typestate::AgentScope;

pub const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

struct CachedAgent {
    family: IpFamily,
    proxy: String,
    agent: ureq::Agent,
}

pub(crate) struct NetworkAgent(Mutex<Vec<CachedAgent>>);

impl NetworkAgent {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    pub(crate) fn get_with(
        &self,
        settings: &crate::store::Settings,
        family: IpFamily,
        configure: impl FnOnce(ConfigBuilder<AgentScope>) -> ConfigBuilder<AgentScope>,
    ) -> ureq::Agent {
        let mut cached = self.0.lock();
        cached.retain(|c| c.proxy == settings.proxy);
        if let Some(current) = cached.iter().find(|c| c.family == family) {
            return current.agent.clone();
        }
        let mut builder = configure(ureq::Agent::config_builder()).ip_family(family);
        if !settings.proxy.trim().is_empty() {
            if let Ok(proxy) = ureq::Proxy::new(&settings.proxy) {
                builder = builder.proxy(Some(proxy));
            }
        }
        let agent = builder.build().new_agent();
        cached.push(CachedAgent {
            family,
            proxy: settings.proxy.clone(),
            agent: agent.clone(),
        });
        agent
    }
}

/// Set once YouTube's bot check was passed by switching address family (see
/// `switch_family`): new requests then use the other family for the rest of the session.
static SWITCHED: AtomicBool = AtomicBool::new(false);

/// The address family new requests use: the "Use IPv4 only" setting, turned
/// around while `switch_family` is in effect.
pub fn family(settings: &crate::store::Settings) -> IpFamily {
    match (settings.ipv4_only, SWITCHED.load(Ordering::Relaxed)) {
        (false, false) => IpFamily::Any,
        (false, true) | (true, false) => IpFamily::Ipv4Only,
        (true, true) => IpFamily::Ipv6Only,
    }
}

/// YouTube's bot check is per address, and on some networks it flags the IPv6
/// address and not the IPv4 one, or the other way round. Flips the family new
/// requests use; false when a proxy decides the route.
pub fn switch_family() -> bool {
    if crate::store::proxy_setting().is_some() {
        return false;
    }
    SWITCHED.fetch_xor(true, Ordering::Relaxed);
    true
}

/// The yt-dlp flag for the family new requests use.
pub fn ytdlp_family_arg() -> Option<&'static str> {
    match family(&crate::store::settings_snapshot()) {
        IpFamily::Any => None,
        IpFamily::Ipv4Only => Some("--force-ipv4"),
        IpFamily::Ipv6Only => Some("--force-ipv6"),
    }
}

/// googlevideo URLs carry the address they were handed out to (`ip=` or
/// `/ip/<addr>/`) and only play from it: the family to fetch such a URL with.
pub fn family_of_url(url: &str) -> Option<IpFamily> {
    let ip = url
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("ip="))
        .or_else(|| url.split_once("/ip/").map(|(_, rest)| rest))?;
    let ip = ip.split(['/', '&', '?']).next()?;
    if ip.contains(':') || ip.to_ascii_lowercase().contains("%3a") {
        Some(IpFamily::Ipv6Only)
    } else if !ip.is_empty() && ip.chars().all(|c| c.is_ascii_digit() || c == '.') {
        Some(IpFamily::Ipv4Only)
    } else {
        None
    }
}

pub fn shared_agent() -> ureq::Agent {
    static AGENT: NetworkAgent = NetworkAgent::new();
    let settings = crate::store::settings_snapshot();
    AGENT.get_with(&settings, family(&settings), |b| {
        b.timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .max_idle_connections(32)
            .max_idle_connections_per_host(12)
            .http_status_as_error(false)
            .user_agent(BROWSER_UA)
    })
}

/// Agent for stream proxy requests: binds to the IP family embedded in a
/// googlevideo URL (so playing streams keep working across a family switch)
/// and uses short connect/idle-read timeouts so stalled connections fail over fast.
pub fn proxy_agent(url: &str) -> ureq::Agent {
    static AGENT: NetworkAgent = NetworkAgent::new();
    let settings = crate::store::settings_snapshot();
    let fam = family_of_url(url)
        .filter(|_| crate::store::proxy_setting().is_none())
        .unwrap_or_else(|| family(&settings));
    AGENT.get_with(&settings, fam, |b| {
        b.timeout_connect(Some(Duration::from_secs(3)))
            .timeout_recv_response(Some(Duration::from_secs(8)))
            .timeout_per_read(Some(Duration::from_secs(10)))
            .max_idle_connections(32)
            .max_idle_connections_per_host(12)
            .http_status_as_error(false)
            .user_agent(BROWSER_UA)
    })
}

fn agent() -> ureq::Agent {
    shared_agent()
}

pub fn get_bytes(url: &str, headers: &[(&str, &str)]) -> Result<Vec<u8>> {
    let mut req = agent().get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.call().with_context(|| format!("GET {url}"))?;
    let status = resp.status().as_u16();
    let mut buf = Vec::new();
    resp.body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .reader()
        .read_to_end(&mut buf)?;
    if status >= 400 {
        return Err(anyhow!("HTTP {status} for {url}"));
    }
    Ok(buf)
}

pub fn get_text(url: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&get_bytes(url, &[])?).into_owned())
}

pub fn get_json(url: &str) -> Result<Value> {
    let b = get_bytes(url, &[("Accept", "application/json")])?;
    serde_json::from_slice(&b).context("invalid json")
}

/// Returns (status, json)
pub fn get_json_status(url: &str) -> Result<(u16, Value)> {
    let mut resp = agent().get(url).header("Accept", "application/json").call()?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

pub fn post_json(url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<Value> {
    let mut req = agent().post(url).header("Content-Type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req
        .send(serde_json::to_vec(body)?)
        .with_context(|| format!("POST {url}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_string()?;
    if status >= 400 {
        return Err(anyhow!("HTTP {status}: {}", text.chars().take(300).collect::<String>()));
    }
    serde_json::from_str(&text).context("invalid json")
}

/// POST returning the status code and JSON body even for error statuses.
pub fn post_json_status(url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let mut req = agent().post(url).header("Content-Type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.send(serde_json::to_vec(body)?).with_context(|| format!("POST {url}"))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// Streaming download to a writer with progress callback (downloaded, total).
pub fn download_to(
    url: &str,
    out: &mut dyn std::io::Write,
    mut progress: impl FnMut(u64, Option<u64>) -> bool,
) -> Result<()> {
    let mut resp = agent().get(url).call()?;
    if resp.status().as_u16() >= 400 {
        return Err(anyhow!("HTTP {}", resp.status()));
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let mut reader = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        if !progress(done, total) {
            return Err(anyhow!("cancelled"));
        }
    }
    Ok(())
}

pub fn urlencode(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// Decodes %XX escapes and '+' (query strings).
pub fn urldecode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_address_family_a_stream_url_is_bound_to() {
        assert_eq!(
            family_of_url("https://r1.googlevideo.com/videoplayback?expire=1&ip=90.231.8.221&id=x"),
            Some(IpFamily::Ipv4Only)
        );
        assert_eq!(
            family_of_url("https://r1.googlevideo.com/videoplayback?ip=2a02%3A1234%3A%3A1&id=x"),
            Some(IpFamily::Ipv6Only)
        );
        assert_eq!(
            family_of_url("https://manifest.googlevideo.com/api/manifest/hls_variant/expire/1/ip/2a02:1234::1/id/x/file/index.m3u8"),
            Some(IpFamily::Ipv6Only)
        );
        assert_eq!(
            family_of_url("https://manifest.googlevideo.com/api/manifest/hls_playlist/ip/90.231.8.221/itag/96/index.m3u8"),
            Some(IpFamily::Ipv4Only)
        );
        assert_eq!(family_of_url("https://www.youtube.com/api/timedtext?v=x&lang=en"), None);
        assert_eq!(family_of_url("https://example.com/?skip=1"), None);
    }

    #[test]
    fn family_respects_ipv4_only_setting() {
        let mut s = crate::store::Settings::default();
        let was_switched = SWITCHED.load(Ordering::Relaxed);
        SWITCHED.store(false, Ordering::Relaxed);
        s.ipv4_only = false;
        assert_eq!(family(&s), IpFamily::Any);
        s.ipv4_only = true;
        assert_eq!(family(&s), IpFamily::Ipv4Only);
        SWITCHED.store(true, Ordering::Relaxed);
        assert_eq!(family(&s), IpFamily::Ipv6Only);
        s.ipv4_only = false;
        assert_eq!(family(&s), IpFamily::Ipv4Only);
        SWITCHED.store(was_switched, Ordering::Relaxed);
    }
}
