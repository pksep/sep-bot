use anyhow::{Result, bail, ensure};
use futures_util::StreamExt;
use ipnet::IpNet;
use reqwest::{Client, Url, redirect};
use serde_json::Value;
use std::{
    net::{IpAddr, SocketAddr},
    sync::LazyLock,
    time::Duration,
};

static PRIVATE: LazyLock<Vec<IpNet>> = LazyLock::new(|| {
    "0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.0.2.0/24 192.168.0.0/16 198.18.0.0/15 198.51.100.0/24 203.0.113.0/24 224.0.0.0/4 240.0.0.0/4 ::/128 ::1/128 64:ff9b:1::/48 100::/64 2001::/23 2001:db8::/32 2002::/16 fc00::/7 fe80::/10 fec0::/10 ff00::/8".split_whitespace().map(|s|s.parse().expect("valid network")).collect()
});

pub fn blocked(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    PRIVATE.iter().any(|n| n.contains(&ip))
}

pub fn checked_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("URL is invalid"))?;
    ensure!(url.scheme() == "https", "Only HTTPS URLs are allowed");
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Credentials in URLs are not allowed"
    );
    Ok(url)
}

pub fn select_public(addresses: &[SocketAddr]) -> Result<SocketAddr> {
    let first = addresses
        .first()
        .ok_or_else(|| anyhow::anyhow!("URL hostname did not resolve"))?;
    ensure!(
        addresses.iter().all(|a| !blocked(a.ip())),
        "URL resolves to a blocked network address"
    );
    Ok(*first)
}

pub async fn resolve(raw: &str) -> Result<(Url, String, SocketAddr)> {
    let url = checked_url(raw)?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("Missing hostname"))?
        .trim_matches(['[', ']'])
        .to_owned();
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::net::lookup_host((host.as_str(), port))
            .await?
            .collect(),
    };
    Ok((url, host, select_public(&addresses)?))
}

pub const MAX_PAYLOAD: usize = 1024 * 1024;
pub const MAX_RESPONSE: u64 = 64 * 1024;
pub const TIMEOUT: Duration = Duration::from_secs(10);

pub async fn within_deadline<T>(
    timeout: Duration,
    task: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(timeout, task)
        .await
        .map_err(|_| anyhow::anyhow!("HTTPS request timed out"))?
}
pub fn check_response(status: u16, size: u64, limit: u64) -> Result<()> {
    ensure!(
        !(300..400).contains(&status),
        "HTTPS redirects are not allowed"
    );
    ensure!(size <= limit, "HTTPS response is too large");
    Ok(())
}
pub async fn deliver_with<F, Fut>(
    raw: &str,
    secret: Option<&str>,
    payload: &Value,
    post: F,
) -> Result<u16>
where
    F: FnOnce(String, Option<String>, Vec<u8>, Duration, u64) -> Fut,
    Fut: Future<Output = Result<u16>>,
{
    let body = serde_json::to_vec(payload)?;
    ensure!(body.len() <= MAX_PAYLOAD, "Webhook payload is too large");
    let status = within_deadline(
        TIMEOUT,
        post(
            raw.to_owned(),
            secret.map(str::to_owned),
            body,
            TIMEOUT,
            MAX_RESPONSE,
        ),
    )
    .await?;
    if !(200..300).contains(&status) {
        bail!("Webhook returned HTTP {status}")
    }
    Ok(status)
}
pub async fn deliver(raw: &str, secret: Option<&str>, payload: &Value) -> Result<u16> {
    deliver_with(
        raw,
        secret,
        payload,
        |raw, secret, body, _timeout, max| async move {
            let (url, host, addr) = resolve(&raw).await?;
            let client = Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(redirect::Policy::none())
                .resolve(&host, addr)
                .build()?;
            let mut req = client
                .post(url)
                .header("content-type", "application/json")
                .body(body);
            if let Some(s) = secret.filter(|s| !s.is_empty()) {
                req = req.header("X-Telegram-Bot-Api-Secret-Token", s);
            }
            let reply = req.send().await.map_err(reqwest::Error::without_url)?;
            let status = reply.status();
            check_response(status.as_u16(), reply.content_length().unwrap_or(0), max)?;
            let mut stream = reply.bytes_stream();
            let mut received = 0u64;
            while let Some(chunk) = stream.next().await {
                received += chunk.map_err(reqwest::Error::without_url)?.len() as u64;
                check_response(status.as_u16(), received, max)?;
            }
            Ok(status.as_u16())
        },
    )
    .await
}
