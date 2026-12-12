//! Skyward's own releases on GitHub: which is the newest, and the zip in
//! it for one phone, as the release workflow names each phone's.

use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use ureq::http::header::{AUTHORIZATION, LOCATION, RANGE};
use ureq::http::{HeaderValue, Response, Uri};

/// Where GitHub answers which release of Skyward is the newest.
pub const LATEST: &str = "https://api.github.com/repos/kirklin/skyward/releases/latest";
pub const RAPHAEL_LATEST: &str = "https://api.github.com/repos/chen2940/Skyward_rapheal/releases/latest";

const RAPHAEL_ASSET_API: &str = "https://api.github.com/repos/chen2940/Skyward_rapheal/releases/assets/";

/// The version of GitHub's API the answer is read as.
const API_VERSION: &str = "2022-11-28";

/// A temporary Contents: read credential for the Raphael release repository.
/// The value must never appear in worker errors or logs.
pub struct RaphaelToken(HeaderValue);

impl RaphaelToken {
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("open the temporary Raphael GitHub token"),
        };
        let meta = file.metadata().context("inspect the temporary Raphael GitHub token")?;
        ensure!(meta.is_file() && meta.uid() == 0 && meta.mode() & 0o777 == 0o600, "the Raphael GitHub token must be a root-owned regular file with mode 0600");
        let mut value = String::new();
        file.take(513).read_to_string(&mut value).context("read the temporary Raphael GitHub token")?;
        ensure!(value.len() <= 512, "the Raphael GitHub token is too long");
        Self::parse(value.trim()).map(Some)
    }

    fn parse(value: &str) -> Result<Self> {
        ensure!(!value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "the Raphael GitHub token has an invalid format");
        let mut header = HeaderValue::from_str(&format!("Bearer {value}")).context("invalid Raphael GitHub token header")?;
        header.set_sensitive(true);
        Ok(Self(header))
    }

    pub fn latest(&self, agent: &ureq::Agent, device: &str, running: &str) -> Result<Newest> {
        let mut response = agent.get(RAPHAEL_LATEST)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("User-Agent", format!("Skyward/{running}"))
            .header(AUTHORIZATION, self.0.clone())
            .config().max_redirects(0).build().call()
            .context("ask GitHub for the latest Raphael release")?;
        ensure!(response.status().is_success(), "Raphael release lookup returned {}", response.status());
        let body = response.body_mut().read_to_string().context("read GitHub's Raphael release")?;
        newest(&body, device, running)
    }

    /// GitHub sends the bytes directly or gives a short-lived HTTPS URL.
    /// In both cases use GET, preserving the offset without forwarding the token.
    pub fn open_asset(&self, agent: &ureq::Agent, url: &str, running: &str, have: u64) -> Result<Response<ureq::Body>> {
        ensure!(raphael_asset_api(url), "GitHub returned an asset outside the Raphael release API");
        let get = |url: &str| {
            let mut request = agent.get(url).header("User-Agent", format!("Skyward/{running}"));
            if have > 0 {
                request = request.header(RANGE, format!("bytes={have}-"));
            }
            request
        };
        let response = get(url)
            .header("Accept", "application/octet-stream")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header(AUTHORIZATION, self.0.clone())
            .config().max_redirects(0).build().call()
            .context("ask GitHub for the Raphael release asset")?;
        if !response.status().is_redirection() {
            return Ok(response);
        }
        let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok())
            .context("GitHub did not give an address for its Raphael release asset")?;
        let target: Uri = location.parse().context("GitHub gave an invalid Raphael asset address")?;
        ensure!(target.scheme_str() == Some("https") && target.host().is_some(), "GitHub gave a non-HTTPS Raphael asset address");
        get(location).config().https_only(true).build().call()
            .map_err(|_| anyhow::anyhow!("connect to GitHub's asset download server"))
    }
}

fn raphael_asset_api(url: &str) -> bool {
    url.strip_prefix(RAPHAEL_ASSET_API).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// The newest release, as the build of Skyward that asked sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newest {
    /// Its version, such as 0.1.4.
    pub version: String,
    /// It is newer than the build that asked.
    pub newer: bool,
    /// Its zip for the phone; none when it has none.
    pub build: Option<Build>,
}

/// A phone's zip in a release, which holds Skyward's image for the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// The zip's own name, such as
    /// skyward-v0.1.4-ishtar-OS3.0.308.0.WMACNXM.zip.
    pub name: String,
    /// Where GitHub's API hands it out, which [`locate`] asks for where the
    /// file itself is.
    pub url: String,
    /// The release's own link to it on github.com.
    pub link: String,
    pub size: u64,
    /// Its SHA-256 as GitHub gives it, in hex.
    pub sha256: String,
}

impl Build {
    /// Where to download the zip from, in the order to try: the file's own
    /// short-lived address, where GitHub's API gave one, then the release's
    /// link on github.com, which some networks do not reach.
    pub fn sources(&self, located: Option<String>) -> Vec<String> {
        located.into_iter().chain([self.link.clone()]).collect()
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    url: String,
    name: String,
    size: u64,
    /// The digest GitHub took of the file as it was uploaded, such as
    /// `sha256:` and the SHA-256 in hex.
    digest: Option<String>,
    browser_download_url: String,
}

/// Why GitHub turned a question down, as it says.
#[derive(Deserialize)]
struct Message {
    message: String,
}

/// A Raphael version carries the upstream version followed by the local
/// revision. Test builds and older unadorned images can update to releases.
fn raphael_version(version: &str) -> Result<(semver::Version, Option<(u64, u64)>)> {
    let Some((upstream, revision)) = version.split_once(".raphael.") else {
        return Ok((semver::Version::parse(version)?, None));
    };
    // R6 and R7 require an integer revision in the GitHub tag.
    let revision = if version == "0.5.2.raphael.r71" { "r7.1" } else { revision };
    let (published, number) = if let Some(number) = revision.strip_prefix('r') {
        (true, number)
    } else if let Some(number) = revision.strip_prefix("test") {
        (false, number)
    } else {
        bail!("invalid Raphael revision {revision}");
    };
    let positive = |digits: &str| -> Result<u64> {
        ensure!(!digits.is_empty() && digits.len() <= 10 && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit()),
            "invalid Raphael revision {revision}");
        Ok(digits.parse()?)
    };
    let number = match number.split_once('.') {
        Some((major, patch)) if published => (positive(major)?, positive(patch)?),
        _ => (positive(number)?, 0),
    };
    Ok((semver::Version::parse(upstream)?, published.then_some(number)))
}

/// The newest release that `answer`, GitHub's answer at [`LATEST`], tells
/// of, and its zip for the phone `codename` names, as the build of version
/// `running` sees it.
pub fn newest(answer: &str, codename: &str, running: &str) -> Result<Newest> {
    let release: Release = serde_json::from_str(answer).context("read GitHub's answer")?;
    let tag = release.tag_name;
    let version = tag.strip_prefix('v').with_context(|| format!("the newest release is tagged {tag}, which is not v and a version"))?;
    let newer = if matches!(codename, "raphael-dynamic" | "raphael-dual") {
        let published = raphael_version(version).with_context(|| format!("the newest release is tagged {tag}"))?;
        ensure!(published.1.is_some(), "the newest release {tag} does not name a Raphael release revision");
        let installed = raphael_version(running).with_context(|| format!("this build's version is {running}"))?;
        published > installed
    } else {
        let published = semver::Version::parse(version).with_context(|| format!("the newest release is tagged {tag}"))?;
        let installed = semver::Version::parse(running).with_context(|| format!("this build's version is {running}"))?;
        published > installed
    };
    // Each zip is named skyward-, the tag, the phone's codename, and the
    // stock build the image is made on.
    let start = format!("skyward-{tag}-{codename}-");
    let dual = format!("skyward-{tag}-raphael.zip");
    let build = match release.assets.into_iter().rev().filter(|a| {
        if codename == "raphael-dual" && a.name == dual { return true; }
        a.name.strip_prefix(&start).and_then(|suffix| suffix.strip_suffix(".zip"))
            .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains(['/', '\\'])
                && (codename != "raphael" || !(suffix.starts_with("dynamic-") || suffix.starts_with("dual-"))))
    }).max_by_key(|a| codename == "raphael-dual" && a.name == dual) {
        None => None,
        Some(a) => {
            let sha256 = a.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).with_context(|| format!("GitHub gives no SHA-256 of {}", a.name))?;
            ensure!(sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()), "GitHub gives {} the SHA-256 {sha256}", a.name);
            Some(Build { sha256: sha256.to_lowercase(), name: a.name, url: a.url, link: a.browser_download_url, size: a.size })
        }
    };
    let display = if codename.starts_with("raphael-") && version == "0.5.2.raphael.r71" { "0.5.2.raphael.r7.1" } else { version };
    Ok(Newest { version: display.to_string(), newer, build })
}

/// Ask GitHub for Skyward's newest release, and its zip for the phone
/// `codename` names, as the build of version `running`.
pub fn ask(agent: &ureq::Agent, codename: &str, running: &str) -> Result<Newest> {
    ask_at(agent, LATEST, codename, running)
}

pub fn ask_at(agent: &ureq::Agent, latest: &str, codename: &str, running: &str) -> Result<Newest> {
    let mut response = agent
        .get(latest)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", format!("Skyward/{running}"))
        .call()
        .with_context(|| format!("ask {latest}"))?;
    let status = response.status();
    let body = response.body_mut().read_to_string().with_context(|| format!("read the answer of {latest}"))?;
    if !status.is_success() {
        bail!(refusal(status, &body));
    }
    newest(&body, codename, running)
}

/// Where the file a build's `url` hands out is now, as GitHub's API sends
/// the build of version `running` that asks for it on: a short-lived
/// address of the file itself, away from github.com.
pub fn locate(agent: &ureq::Agent, url: &str, running: &str) -> Result<String> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/octet-stream")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", format!("Skyward/{running}"))
        .config()
        .max_redirects(0)
        .build()
        .call()
        .with_context(|| format!("ask {url}"))?;
    let status = response.status();
    if status.is_redirection() {
        let location = response.headers().get(ureq::http::header::LOCATION).with_context(|| format!("GitHub answered {status}, and names no address"))?;
        return Ok(location.to_str().context("GitHub names an address that is not text")?.to_string());
    }
    ensure!(!status.is_success(), "GitHub sends the file itself in its answer, at no address of its own");
    let body = response.body_mut().read_to_string().with_context(|| format!("read the answer of {url}"))?;
    bail!(refusal(status, &body))
}

/// Why GitHub turned a question down, as it says, as when too many questions
/// came from the address that asked.
fn refusal(status: ureq::http::StatusCode, body: &str) -> String {
    match serde_json::from_str::<Message>(body) {
        Ok(m) => format!("GitHub answered {status}: {}", m.message),
        Err(_) => format!("GitHub answered {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_raphael_download_keeps_the_token_on_the_release_api() {
        use ureq::http::Request;
        use ureq::middleware::{Middleware, MiddlewareNext};
        use ureq::{Agent, Body, SendBody};

        const ASSET: &str = "https://api.github.com/repos/chen2940/Skyward_rapheal/releases/assets/42";
        const SIGNED: &str = "https://release-assets.githubusercontent.com/file?signature=test";
        const TOKEN: &str = "github_pat_test";

        struct ReleaseApi(bool);
        impl Middleware for ReleaseApi {
            fn handle(&self, request: Request<SendBody>, _: MiddlewareNext<'_>) -> Result<Response<Body>, ureq::Error> {
                assert_eq!(request.method(), "GET");
                assert_eq!(request.headers()[RANGE], "bytes=2-");
                if request.uri() == ASSET {
                    assert_eq!(request.headers()[AUTHORIZATION], format!("Bearer {TOKEN}"));
                    assert!(request.headers()[AUTHORIZATION].is_sensitive());
                    assert_eq!(request.headers()["accept"], "application/octet-stream");
                    if self.0 {
                        return Ok(Response::builder().status(302).header(LOCATION, SIGNED).body(Body::builder().data("")).unwrap());
                    }
                    return Ok(Response::builder().status(200).body(Body::builder().data("PK1234")).unwrap());
                }
                assert!(self.0);
                assert_eq!(request.uri(), SIGNED);
                assert!(!request.headers().contains_key(AUTHORIZATION));
                Ok(Response::builder().status(206).body(Body::builder().data("1234")).unwrap())
            }
        }

        let token = RaphaelToken::parse(TOKEN).unwrap();
        for (redirect, status, body) in [(true, 206, "1234"), (false, 200, "PK1234")] {
            let agent: Agent = Agent::config_builder().middleware(ReleaseApi(redirect)).build().into();
            for unrelated in [SIGNED, "https://api.github.com/repos/kirklin/skyward/releases/assets/42", "https://api.github.com/repos/chen2940/Skyward_rapheal/releases/assets/42?token=x"] {
                assert!(token.open_asset(&agent, unrelated, "test", 2).is_err());
            }
            let mut response = token.open_asset(&agent, ASSET, "test", 2).unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.body_mut().read_to_string().unwrap(), body);
        }
    }

    #[test]
    fn raphael_asset_selection_keeps_static_and_retrofit_separate() {
        use serde_json::json;
        let asset = |name: &str| json!({
            "name": name, "size": 2048, "url": "https://api.github.com/asset",
            "browser_download_url": "https://github.com/asset", "digest": format!("sha256:{}", "a".repeat(64)),
        });
        let dynamic = "skyward-v0.6.0.raphael.r2-raphael-dynamic-helium.zip";
        let stock = "skyward-v0.6.0-raphael-V12.5.6.0.RFKCNXM.zip";
        let release = json!({"tag_name": "v0.6.0.raphael.r2", "assets": [asset(dynamic), asset(stock)]}).to_string();
        let retrofit = newest(&release, "raphael-dynamic", "0.5.1").unwrap();
        assert!(retrofit.newer);
        assert_eq!(retrofit.build.unwrap().name, dynamic);
        let static_release = json!({"tag_name": "v0.6.0", "assets": [asset("skyward-v0.6.0-raphael-dynamic-helium.zip"), asset(stock)]}).to_string();
        assert_eq!(newest(&static_release, "raphael", "0.5.1").unwrap().build.unwrap().name, stock);
        assert!(newest(&static_release, "raphael-dynamic", "0.5.1").is_err());
    }

    #[test]
    fn a_dual_release_never_offers_the_dynamic_only_asset() {
        use serde_json::json;
        let tag = "v0.6.0.raphael.r2";
        let asset = |edition: &str| json!({"name": format!("skyward-{tag}-raphael-{edition}-helium.zip"),
            "url": "https://api.github.com/asset", "browser_download_url": "https://github.com/asset",
            "size": 12, "digest": format!("sha256:{}", "b".repeat(64))});
        let dynamic = asset("dynamic");
        let dual = asset("dual");
        let answer = json!({"tag_name": tag, "assets": [dynamic]}).to_string();
        assert!(newest(&answer, "raphael-dual", "0.6.0.raphael.test53").unwrap().build.is_none());
        let answer = json!({"tag_name": tag, "assets": [dynamic, dual]}).to_string();
        let found = newest(&answer, "raphael-dual", "0.6.0.raphael.r1").unwrap();
        assert!(found.newer);
        assert_eq!(found.build.unwrap().name, dual["name"].as_str().unwrap());
    }

    #[test]
    fn raphael_r71_is_r7_dot_1_and_dual_can_read_both_asset_names() {
        let tag = "v0.5.2.raphael.r71";
        let legacy = format!("skyward-{tag}-raphael-dual-ota.zip");
        let canonical = format!("skyward-{tag}-raphael.zip");
        let asset = |name: &str| serde_json::json!({"name": name, "size": 10,
            "url": "https://api.github.com/asset", "browser_download_url": "https://github.com/asset",
            "digest": format!("sha256:{}", "b".repeat(64))});
        for (assets, expected) in [(vec![asset(&legacy)], &legacy), (vec![asset(&legacy), asset(&canonical)], &canonical)] {
            let release = serde_json::json!({"tag_name": tag, "assets": assets}).to_string();
            for (running, newer) in [("0.5.1.raphael.r6", true), ("0.5.2.raphael.r7", true),
                ("0.5.2.raphael.r7.1", false), ("0.5.2.raphael.r8", false)] {
                let found = newest(&release, "raphael-dual", running).unwrap();
                assert_eq!(found.version, "0.5.2.raphael.r7.1");
                assert_eq!(found.newer, newer);
                assert_eq!(&found.build.unwrap().name, expected);
            }
            assert!(newest(&release, "raphael-dynamic", "0.5.1.raphael.r6").unwrap().build.is_none());
        }
        assert!(raphael_version("0.5.2.raphael.r8").unwrap() > raphael_version("0.5.2.raphael.r7.1").unwrap());
        assert!(raphael_version("0.5.2.raphael.r7.0").is_err());
        assert!(raphael_version("0.5.2.raphael.test7.1").is_err());
    }

    #[test]
    fn raphael_revisions_are_compared_numerically_after_the_upstream_version() {
        let release = |tag| serde_json::json!({"tag_name": tag, "assets": []}).to_string();
        let answer = release("v0.5.1.raphael.r10");
        for (running, newer) in [
            ("0.5.1", true),
            ("0.5.1.raphael.test18", true),
            ("0.5.1.raphael.r2", true),
            ("0.5.1.raphael.r10", false),
            ("0.5.1.raphael.r11", false),
            ("0.5.2.raphael.test1", false),
            ("0.5.0.raphael.r99", true),
        ] {
            assert_eq!(newest(&answer, "raphael-dynamic", running).unwrap().newer, newer, "{running}");
        }
        assert!(newest(&release("v0.5.1.raphael.test18"), "raphael-dynamic", "0.5.1").is_err());
        assert!(newest(&release("v0.5.1.raphael.r01"), "raphael-dynamic", "0.5.1").is_err());
    }

    /// What GitHub answered of the newest release on 2026-11-07, with the
    /// parts that do not matter here left out.
    const ANSWERED_013: &str = r#"{"url":"https://api.github.com/repos/kirklin/skyward/releases/437365758","tag_name":"v0.1.3","name":"v0.1.3","draft":false,"prerelease":false,"assets":[{"url":"https://api.github.com/repos/kirklin/skyward/releases/assets/719751468","id":719751468,"name":"SHA256SUMS","label":"","content_type":"application/octet-stream","state":"uploaded","size":2337,"digest":"sha256:052f9ca757baeb2eac78c8e546bcc54178f6bb9bf9e5bde53fa81b3f48448957","browser_download_url":"https://github.com/kirklin/skyward/releases/download/v0.1.3/SHA256SUMS"},{"url":"https://api.github.com/repos/kirklin/skyward/releases/assets/719751598","id":719751598,"name":"skyward-v0.1.3-ishtar-OS3.0.308.0.WMACNXM.zip","label":"Xiaomi 13 Ultra (ishtar)","content_type":"application/zip","state":"uploaded","size":42739608,"digest":"sha256:62b66f7d13a0eb6c9af3359b5ec6f9c223fd9a86b1f8abab3e9d2646cb2ce534","browser_download_url":"https://github.com/kirklin/skyward/releases/download/v0.1.3/skyward-v0.1.3-ishtar-OS3.0.308.0.WMACNXM.zip"},{"url":"https://api.github.com/repos/kirklin/skyward/releases/assets/719751747","id":719751747,"name":"skyward-v0.1.3-nezha-OS4.0.4.0.XPACNXM.zip","label":"Xiaomi 17 Ultra (nezha)","content_type":"application/zip","state":"uploaded","size":43145196,"digest":"sha256:9f6165079529418d8f6635beddfdd9abf9a70c89d69eb467a9922b0db69bfaf1","browser_download_url":"https://github.com/kirklin/skyward/releases/download/v0.1.3/skyward-v0.1.3-nezha-OS4.0.4.0.XPACNXM.zip"}]}"#;

    #[test]
    fn the_newest_release_gives_the_zip_for_the_phone() {
        let n = newest(ANSWERED_013, "ishtar", "0.1.2").unwrap();
        assert_eq!(n.version, "0.1.3");
        assert!(n.newer);
        assert_eq!(
            n.build,
            Some(Build {
                name: "skyward-v0.1.3-ishtar-OS3.0.308.0.WMACNXM.zip".into(),
                url: "https://api.github.com/repos/kirklin/skyward/releases/assets/719751598".into(),
                link: "https://github.com/kirklin/skyward/releases/download/v0.1.3/skyward-v0.1.3-ishtar-OS3.0.308.0.WMACNXM.zip".into(),
                size: 42739608,
                sha256: "62b66f7d13a0eb6c9af3359b5ec6f9c223fd9a86b1f8abab3e9d2646cb2ce534".into(),
            })
        );
        assert_eq!(newest(ANSWERED_013, "nezha", "0.1.2").unwrap().build.unwrap().size, 43145196);
    }

    #[test]
    fn a_zip_is_downloaded_from_where_github_sends_it_then_from_its_link() {
        let build = newest(ANSWERED_013, "ishtar", "0.1.2").unwrap().build.unwrap();
        let link = "https://github.com/kirklin/skyward/releases/download/v0.1.3/skyward-v0.1.3-ishtar-OS3.0.308.0.WMACNXM.zip";
        assert_eq!(build.sources(Some("https://release-assets.githubusercontent.com/a?sig=1".into())), ["https://release-assets.githubusercontent.com/a?sig=1", link]);
        assert_eq!(build.sources(None), [link], "where GitHub's API gave no address");
    }

    /// A server on this computer that answers one request with `answer`,
    /// and gives the request it had.
    fn server(answer: String) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/repos/kirklin/skyward/releases/assets/719751598", listener.local_addr().unwrap());
        let held = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            while !request.ends_with(b"\r\n\r\n") {
                let n = s.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..n]);
            }
            s.write_all(answer.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (url, held)
    }

    #[test]
    fn github_s_api_sends_a_zip_on_to_where_the_file_is() {
        let agent = crate::http::agent(Default::default());
        let sent_on = "HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/a?sig=1\r\nContent-Length: 0\r\n\r\n";
        let (url, held) = server(sent_on.into());
        assert_eq!(locate(&agent, &url, "0.1.2").unwrap(), "https://release-assets.githubusercontent.com/a?sig=1", "the address, not followed");
        let request = held.join().unwrap().to_lowercase();
        assert!(request.contains("accept: application/octet-stream\r\n"), "asked for the file itself: {request}");
        assert!(request.contains("user-agent: skyward/0.1.2\r\n"), "{request}");
        let why = r#"{"message":"API rate limit exceeded for 203.0.113.7"}"#;
        let (url, _) = server(format!("HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{why}", why.len()));
        assert_eq!(locate(&agent, &url, "0.1.2").unwrap_err().to_string(), "GitHub answered 403 Forbidden: API rate limit exceeded for 203.0.113.7");
        let (url, _) = server("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nPK".into());
        assert!(locate(&agent, &url, "0.1.2").is_err(), "the file itself, with no address to download it from again");
    }

    #[test]
    fn a_release_is_newer_only_than_an_older_build() {
        assert!(!newest(ANSWERED_013, "ishtar", "0.1.3").unwrap().newer, "the same version");
        assert!(!newest(ANSWERED_013, "ishtar", "0.2.0").unwrap().newer, "a build ahead of every release");
        assert!(newest(ANSWERED_013, "ishtar", "0.1.3-rc.1").unwrap().newer, "a build before the release it led to");
        assert!(newest(ANSWERED_013, "ishtar", "0.1").is_err(), "a version this build cannot have");
    }

    #[test]
    fn a_phone_is_found_by_its_whole_codename() {
        assert_eq!(newest(ANSWERED_013, "fuxi", "0.1.2").unwrap().build, None, "a phone the release has no zip for");
        assert_eq!(newest(ANSWERED_013, "ish", "0.1.2").unwrap().build, None, "the start of another phone's codename");
        assert_eq!(newest(ANSWERED_013, "SHA256SUMS", "0.1.2").unwrap().build, None);
    }

    #[test]
    fn a_zip_needs_its_sha256_and_a_release_its_version() {
        let unsummed = ANSWERED_013.replace("\"digest\":\"sha256:62b66f7d13a0eb6c9af3359b5ec6f9c223fd9a86b1f8abab3e9d2646cb2ce534\"", "\"digest\":null");
        let e = newest(&unsummed, "ishtar", "0.1.2").unwrap_err();
        assert_eq!(e.to_string(), "GitHub gives no SHA-256 of skyward-v0.1.3-ishtar-OS3.0.308.0.WMACNXM.zip");
        assert!(newest(&unsummed, "nezha", "0.1.2").is_ok(), "another phone's zip has its own");
        let untagged = ANSWERED_013.replace("\"tag_name\":\"v0.1.3\"", "\"tag_name\":\"nightly\"");
        assert!(newest(&untagged, "ishtar", "0.1.2").is_err());
        assert!(newest("{}", "ishtar", "0.1.2").is_err());
    }
}
