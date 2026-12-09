use anyhow::{Context, Result, bail, ensure};
use std::{io::Read, net::{Ipv4Addr, SocketAddr}, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};
use ureq::{config::Config, http::{Uri, header}, unversioned::{resolver::{ResolvedSocketAddrs, Resolver}, transport::{DefaultConnector, NextTimeout}}};
use url::{Host, Url};
use wasmi::{Engine, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TrapCode};

pub const MAX_MODULE: usize = 512 * 1024;
pub const MAX_URL: usize = 2048;
const LEGACY_HTML: usize = 256 * 1024;
const MAX_HTML: usize = 768 * 1024;
const FALLBACK_HTML: usize = 192 * 1024;
const MAX_OUTPUT: usize = 24 * 1024;
const MAX_ROWS: usize = 120;
const REQUEST_TIME: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub url: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub url: String,
    pub rows: Vec<Row>,
    pub script_only: bool,
    pub truncated: bool,
}

pub struct Renderer {
    engine: Engine,
    module: Module,
}

struct RenderSession {
    store: Store<StoreLimits>,
    instance: Instance,
    memory: Memory,
    input: usize,
    capacity: usize,
}

impl Renderer {
    pub fn new(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= MAX_MODULE && bytes.starts_with(b"\0asm"), "invalid WebView module");
        let mut config = wasmi::Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).context("validate WebView module")?;
        ensure!(module.imports().next().is_none(), "WebView imports are not allowed");
        Ok(Self { engine, module })
    }

    pub fn render(&self, address: &str, html: &[u8]) -> Result<Page> {
        let base = address_url(address)?;
        self.prepare()?.render(base, html)
    }

    fn prepare(&self) -> Result<RenderSession> {
        let limits = StoreLimitsBuilder::new().memory_size(16 << 20).table_elements(1024)
            .instances(1).memories(1).tables(1).build();
        let mut store = Store::new(&self.engine, limits);
        store.limiter(|limits: &mut StoreLimits| limits);
        store.set_fuel(30_000_000)?;
        let instance = Linker::new(&self.engine).instantiate_and_start(&mut store, &self.module)?;
        let memory = instance.get_memory(&store, "memory").context("WebView memory missing")?;
        let version = instance.get_typed_func::<(), u32>(&store, "abi_version")?;
        ensure!(version.call(&mut store, ())? == 1, "unsupported WebView ABI");
        let input = instance.get_typed_func::<(), u32>(&store, "input_ptr")?.call(&mut store, ())? as usize;
        let capacity = if instance.get_export(&store, "input_capacity").is_some() {
            let size = instance.get_typed_func::<(), u32>(&store, "input_capacity")?.call(&mut store, ())? as usize;
            ensure!(size > 0 && size <= memory.data_size(&store).saturating_sub(input), "invalid WebView input capacity");
            size.min(MAX_HTML)
        } else {
            LEGACY_HTML
        };
        Ok(RenderSession { store, instance, memory, input, capacity })
    }
}

impl RenderSession {
    fn render(mut self, base: Url, html: &[u8]) -> Result<Page> {
        ensure!(html.len() <= self.capacity, "page exceeds the size limit");
        self.store.set_fuel((30_000_000 + html.len() as u64 * 1_600).min(500_000_000))?;
        let render = self.instance.get_typed_func::<u32, u32>(&self.store, "render")?;
        self.memory.write(&mut self.store, self.input, html)?;
        let size = render.call(&mut self.store, html.len() as u32)? as usize;
        ensure!(size <= MAX_OUTPUT, "invalid WebView output size");
        let output = self.instance.get_typed_func::<(), u32>(&self.store, "output_ptr")?.call(&mut self.store, ())?;
        let mut text = vec![0; size];
        self.memory.read(&self.store, output as usize, &mut text)?;
        let text = std::str::from_utf8(&text)?;
        let rows = decode_rows(&base, text);
        let script_only = rows.is_empty() && text.lines().any(|row| row == "D\tscript");
        let truncated = text.lines().any(|row| row == "D\tlimit");
        Ok(Page { url: base.into(), rows, script_only, truncated })
    }
}

fn decode_rows(base: &Url, text: &str) -> Vec<Row> {
    text.lines().filter_map(|line| {
        let (kind, value) = line.split_once('\t')?;
        let (url, label) = match kind {
            "T" => (None, value),
            "L" => {
                let (href, label) = value.split_once('\t')?;
                let url = (!href.starts_with('#') && href.len() <= MAX_URL).then(|| base.join(href).ok()).flatten()
                    .filter(allowed).map(String::from);
                (url, label)
            }
            _ => return None,
        };
        let text: String = label.chars().filter(|ch| !ch.is_control() && !matches!(*ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).take(600).collect();
        (!text.trim().is_empty()).then_some(Row { text, url })
    }).take(MAX_ROWS).collect()
}

fn allowed(url: &Url) -> bool {
    url.as_str().len() <= MAX_URL && url.scheme() == "https" && url.username().is_empty()
        && url.password().is_none() && url.port_or_known_default() == Some(443)
        && matches!(url.host(), Some(Host::Domain(name)) if name.contains('.') && !name.ends_with('.') && !name.ends_with(".local") && !name.ends_with(".localhost"))
}

fn address_url(input: &str) -> Result<Url> {
    let input = input.trim();
    ensure!(!input.is_empty() && input.len() <= MAX_URL && !input.contains(['\\', ' ', '\t', '\r', '\n']), "invalid web address");
    let normalized = if input.contains("://") { input.to_owned() } else { format!("https://{input}") };
    let mut url = Url::parse(&normalized).context("invalid web address")?;
    ensure!(allowed(&url), "only public HTTPS sites on port 443 are supported");
    url.set_fragment(None);
    Ok(url)
}

fn public_ip(ip: Ipv4Addr) -> bool {
    let [first, second, third, _] = ip.octets();
    !matches!((first, second, third), (0 | 10 | 127 | 224..=255, _, _) | (100, 64..=127, _)
        | (169, 254, _) | (172, 16..=31, _) | (192, 0, 0 | 2) | (192, 88, 99) | (192, 168, _)
        | (198, 18..=19, _) | (198, 51, 100) | (203, 0, 113))
}

#[derive(Debug)]
struct PublicDns(Ipv4Addr);

impl Resolver for PublicDns {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or_else(|| ureq::Error::BadUri("missing host".into()))?;
        let addresses = skyward_net::dns::lookup(host, &[self.0]).map_err(|error| std::io::Error::other(format!("{error:#}")))?;
        let mut resolved = self.empty();
        for address in addresses.into_iter().filter(|address| public_ip(*address)) {
            if resolved.try_push(SocketAddr::from((address, 443))).is_err() { break; }
        }
        if resolved.is_empty() {
            return Err(std::io::Error::other("site has no public IPv4 address").into());
        }
        Ok(resolved)
    }
}

fn read_prefix(reader: impl Read, capacity: usize, cancelled: &AtomicBool) -> Result<(Vec<u8>, bool)> {
    let mut reader = reader.take((capacity + 1) as u64);
    let mut body = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        ensure!(!cancelled.load(Ordering::Relaxed), "navigation cancelled");
        let size = reader.read(&mut chunk).context("read web response")?;
        if size == 0 { break; }
        body.extend_from_slice(&chunk[..size]);
    }
    let truncated = body.len() > capacity;
    body.truncate(capacity);
    Ok((body, truncated))
}

pub fn browse(renderer: &[u8], address: &str, server: Ipv4Addr, cancelled: &AtomicBool) -> Result<Page> {
    let mut url = address_url(address)?;
    let renderer = Renderer::new(renderer)?;
    let session = renderer.prepare()?;
    let start = Instant::now();
    for _ in 0..=4 {
        ensure!(!cancelled.load(Ordering::Relaxed), "navigation cancelled");
        let left = REQUEST_TIME.saturating_sub(start.elapsed());
        ensure!(!left.is_zero(), "navigation timed out");
        let config = ureq::Agent::config_builder().proxy(None).https_only(true)
            .timeout_global(Some(left)).max_response_header_size(16 * 1024)
            .max_redirects(0).http_status_as_error(false).build();
        let agent = ureq::Agent::with_parts(config, DefaultConnector::new(), PublicDns(server));
        let mut response = agent.get(url.as_str()).header(header::ACCEPT, "text/html, application/xhtml+xml;q=0.9, text/plain;q=0.8").call()?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response.headers().get(header::LOCATION).context("redirect without location")?.to_str()?;
            let target = url.join(location)?;
            ensure!(allowed(&target), "redirect blocked: only public HTTPS sites are supported");
            url = target;
            url.set_fragment(None);
            continue;
        }
        ensure!(response.status().is_success(), "HTTP {}", response.status().as_u16());
        let content_type = response.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next()).unwrap_or_default();
        ensure!(matches!(content_type.trim().to_ascii_lowercase().as_str(), "text/html" | "application/xhtml+xml" | "text/plain"), "only HTML and plain text can be opened");
        let plain = content_type.trim().eq_ignore_ascii_case("text/plain");
        if let Some(encoding) = response.headers().get(header::CONTENT_ENCODING) {
            let encoding = encoding.to_str()?.trim();
            ensure!(matches!(encoding.to_ascii_lowercase().as_str(), "gzip" | "br" | "identity"), "unsupported web response encoding");
        }
        let reader = response.body_mut().with_config().reader();
        let (body, truncated) = read_prefix(reader, session.capacity, cancelled)?;
        if plain {
            let text = String::from_utf8_lossy(&body);
            let mut lines = text.lines().filter(|line| !line.trim().is_empty());
            let rows = lines.by_ref().take(MAX_ROWS).filter_map(|line| decode_rows(&url, &format!("T\t{line}")).pop()).collect();
            return Ok(Page { url: url.into(), rows, script_only: false, truncated: truncated || lines.next().is_some() });
        }
        let result = session.render(url.clone(), &body);
        let (mut page, retried) = match result {
            Err(error) if body.len() > FALLBACK_HTML && error.downcast_ref::<wasmi::Error>()
                .and_then(wasmi::Error::as_trap_code).is_some_and(|code| matches!(code, TrapCode::OutOfFuel | TrapCode::GrowthOperationLimited)) => {
                ensure!(!cancelled.load(Ordering::Relaxed), "navigation cancelled");
                let page = renderer.prepare()?.render(url, &body[..FALLBACK_HTML]).context("WebView could not render the smaller response")?;
                (page, true)
            }
            result => (result.context("WebView could not render the response")?, false),
        };
        page.truncated |= truncated || retried;
        return Ok(page);
    }
    bail!("too many redirects")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bounded_prefix_and_distinguishes_exact_limit() -> Result<()> {
        let cancelled = AtomicBool::new(false);
        let data = vec![b'a'; MAX_HTML + 1];
        let (body, truncated) = read_prefix(data.as_slice(), MAX_HTML, &cancelled)?;
        assert_eq!(body, data[..MAX_HTML]);
        assert!(truncated);
        assert!(!read_prefix(body.as_slice(), MAX_HTML, &cancelled)?.1);
        cancelled.store(true, Ordering::Relaxed);
        assert!(read_prefix(body.as_slice(), MAX_HTML, &cancelled).is_err());
        Ok(())
    }

    #[test]
    fn negotiates_capacity_without_trusting_an_out_of_bounds_buffer() -> Result<()> {
        let module = |export: &str| wat(&format!(r#"(module (memory (export "memory") 16)
            (func (export "abi_version") (result i32) i32.const 1)
            (func (export "input_ptr") (result i32) i32.const 0)
            {export})"#));
        let old = Renderer::new(&module("")?)?.prepare()?;
        assert_eq!(old.capacity, LEGACY_HTML);
        let big = Renderer::new(&module(r#"(func (export "input_capacity") (result i32) i32.const 1048576)"#)?)?.prepare()?;
        assert_eq!(big.capacity, MAX_HTML);
        let invalid = Renderer::new(&module(r#"(func (export "input_capacity") (result i32) i32.const 1048577)"#)?)?;
        assert!(invalid.prepare().is_err());
        Ok(())
    }

    #[test]
    fn bans_non_https_and_local_destinations() {
        for blocked in ["file:///tmp/a", "http://example.org", "example.org:444", "https://u:p@example.org", "127.0.0.1", "https://0x7f000001", "https://[::1]", "foo.local"] {
            assert!(address_url(blocked).is_err(), "{blocked}");
        }
        for blocked in ["10.0.0.1", "169.254.169.254", "127.2.3.4", "192.168.0.1", "100.64.0.1", "224.0.0.1"] {
            assert!(!public_ip(blocked.parse().unwrap()), "{blocked}");
        }
        assert!(public_ip("1.1.1.1".parse().unwrap()));
        assert_eq!(address_url("example.org/a").unwrap().as_str(), "https://example.org/a");
    }

    #[test]
    fn grants_no_imports_and_limits_instructions() -> Result<()> {
        let imports = wat(r#"(module (import "wasi_snapshot_preview1" "fd_read" (func)))"#)?;
        assert!(Renderer::new(&imports).is_err());
        let looping = wat(r#"(module (memory (export "memory") 1)
            (func (export "abi_version") (result i32) i32.const 1)
            (func (export "input_ptr") (result i32) i32.const 0)
            (func (export "render") (param i32) (result i32) (loop $forever br $forever) unreachable))"#)?;
        assert!(Renderer::new(&looping)?.render("example.org", b"<p>").unwrap_err().to_string().contains("fuel"));
        Ok(())
    }

    fn wat(source: &str) -> Result<Vec<u8>> { Ok(wat::parse_str(source)?) }

    #[test]
    fn leaves_unsafe_links_as_text() -> Result<()> {
        let base = address_url("example.org/help/start")?;
        let rows = decode_rows(&base, "T\tHello\nL\t../download\tDocs\nL\tjavascript:alert(1)\tUnsafe\nL\t//127.0.0.1\tLocal\n");
        assert_eq!(rows[1].url.as_deref(), Some("https://example.org/download"));
        assert!(rows[0].url.is_none() && rows[2].url.is_none() && rows[3].url.is_none());
        Ok(())
    }

    #[test]
    #[ignore = "requires the built plugin Wasm"]
    fn external_webview_renders_page() -> Result<()> {
        let bytes = std::fs::read(std::env::var_os("SKYWARD_WEBVIEW_TEST_WASM").context("give WebView fixture path")?)?;
        let page = Renderer::new(&bytes)?.render("https://example.org/help/start", b"<p>Recovery docs</p><a href='../download'>Open docs</a><script>bad()</script>")?;
        assert_eq!(page.rows, vec![Row { text: "Recovery docs".into(), url: None }, Row { text: "Open docs".into(), url: Some("https://example.org/download".into()) }]);
        Ok(())
    }

    #[test]
    #[ignore = "requires the built plugin Wasm version 0.1.1 or newer"]
    fn external_webview_preserves_body_below_inline_scripts() -> Result<()> {
        let bytes = std::fs::read(std::env::var_os("SKYWARD_WEBVIEW_TEST_WASM").context("give WebView fixture path")?)?;
        let script = format!("const sample = '<div>'; if (a < b) init();{}", "renderSettings(config);".repeat(4096));
        let html = format!("<!doctype html><head><script>{script}</script></head><body><h1>恢复文档</h1><noscript><a href='/help'>帮助</a></noscript>");
        let page = Renderer::new(&bytes)?.render("https://example.org/", html.as_bytes())?;
        assert_eq!(page.rows, vec![Row { text: "恢复文档".into(), url: None }, Row { text: "帮助".into(), url: Some("https://example.org/help".into()) }]);
        Ok(())
    }

    #[test]
    #[ignore = "requires the built plugin Wasm version 0.1.2 or newer"]
    fn external_webview_handles_dense_static_pages_and_diagnostics() -> Result<()> {
        let bytes = std::fs::read(std::env::var_os("SKYWARD_WEBVIEW_TEST_WASM").context("give WebView fixture path")?)?;
        let renderer = Renderer::new(&bytes)?;
        let dense = format!("<main><h1>Readable article</h1><p>{}tail marker</p></main>", "<span class='inline-token'>abc</span> ".repeat(5000));
        let page = renderer.render("example.org", dense.as_bytes())?;
        assert!(page.rows.iter().any(|row| row.text == "Readable article"));
        assert!(page.rows.last().is_some_and(|row| row.text.ends_with("tail marker")));
        assert!(!page.script_only && !page.truncated);
        let shell = renderer.render("example.org", b"<title>Only a title</title><script src='/app.js'></script><div id='app'></div>")?;
        assert!(shell.rows.is_empty() && shell.script_only && !shell.truncated);
        let capped = renderer.render("example.org", "<p>Document paragraph</p>".repeat(MAX_ROWS + 1).as_bytes())?;
        assert_eq!(capped.rows.len(), MAX_ROWS);
        assert!(capped.truncated);
        Ok(())
    }

    #[test]
    #[ignore = "requires the built plugin Wasm version 0.1.4 or newer"]
    fn external_webview_reaches_body_after_old_input_limit() -> Result<()> {
        let bytes = std::fs::read(std::env::var_os("SKYWARD_WEBVIEW_TEST_WASM").context("give WebView fixture path")?)?;
        let renderer = Renderer::new(&bytes)?;
        assert_eq!(renderer.prepare()?.capacity, MAX_HTML);
        let html = format!("<!doctype html><head><script>{}</script></head><body><main><h1>Article after large assets</h1></main>", "x".repeat(LEGACY_HTML * 2));
        let old = renderer.render("example.org", &html.as_bytes()[..LEGACY_HTML])?;
        assert!(old.rows.is_empty());
        let page = renderer.render("example.org", html.as_bytes())?;
        assert_eq!(page.rows, vec![Row { text: "Article after large assets".into(), url: None }]);
        Ok(())
    }

    #[test]
    #[ignore = "requires public HTTPS and the built plugin Wasm version 0.1.4 or newer"]
    fn external_webview_reads_large_reference_page() -> Result<()> {
        let bytes = std::fs::read(std::env::var_os("SKYWARD_WEBVIEW_TEST_WASM").context("give WebView fixture path")?)?;
        let dns_server = std::env::var("SKYWARD_WEBVIEW_TEST_DNS")?.parse()?;
        let page = browse(&bytes, "https://doc.rust-lang.org/std/primitive.str.html", dns_server, &AtomicBool::new(false))?;
        assert!(page.rows.iter().any(|row| row.text.contains("string slice")), "expected article text: {page:?}");
        Ok(())
    }

    #[test]
    #[ignore = "requires a public HTTPS connection and the built plugin Wasm"]
    fn external_webview_fetches_https() -> Result<()> {
        let bytes = std::fs::read(std::env::var_os("SKYWARD_WEBVIEW_TEST_WASM").context("give WebView fixture path")?)?;
        let dns_server = std::env::var("SKYWARD_WEBVIEW_TEST_DNS")?.parse()?;
        let address = "https://www.iana.org/domains/reserved";
        let page = browse(&bytes, address, dns_server, &AtomicBool::new(false))?;
        assert!(page.rows.iter().any(|row| row.text.starts_with("Certain domains are set aside")), "expected article text: {page:?}");
        assert_eq!(page.url, address);
        Ok(())
    }
}
