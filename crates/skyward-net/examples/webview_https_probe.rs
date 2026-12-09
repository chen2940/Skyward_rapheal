use anyhow::{Context, Result, ensure};
use std::{io::{Read, Write}, net::Ipv4Addr, sync::{Arc, Mutex}, time::Duration};

fn main() -> Result<()> {
    let dns: Ipv4Addr = std::env::args().nth(1).context("DNS server required")?.parse()?;
    let agent = skyward_net::http::agent(Arc::new(Mutex::new(vec![dns])));
    let mut response = agent.get("https://example.com/")
        .config().timeout_global(Some(Duration::from_secs(20))).max_redirects(0).build()
        .call()?;
    ensure!(response.status().is_success(), "HTTPS status {}", response.status());
    let mime = response.headers().get("content-type").context("missing content type")?.to_str()?;
    ensure!(mime.split(';').next() == Some("text/html"), "expected HTML response");
    let mut bytes = Vec::new();
    response.body_mut().as_reader().take(64 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(!bytes.is_empty() && bytes.len() <= 64 * 1024, "unexpected test page size");
    eprintln!("HTTPS OK: {} bytes of HTML", bytes.len());
    std::io::stdout().write_all(&bytes)?;
    Ok(())
}
