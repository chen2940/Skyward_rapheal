//! Raphael Recovery releases and update packages on GitHub.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

pub const RAPHAEL_LATEST: &str = "https://api.github.com/repos/chen2940/Skyward_raphael/releases/latest";
pub const RAPHAEL_RELEASES: &str = "https://api.github.com/repos/chen2940/Skyward_raphael/releases";
const RELEASES_PER_PAGE: usize = 30;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Test,
}

impl UpdateChannel {
    pub const ALL: [Self; 2] = [Self::Stable, Self::Test];

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Stable => RAPHAEL_LATEST,
            Self::Test => RAPHAEL_RELEASES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unanswered {
    Login,
    Offline(String),
    Failed(String),
}

const RAPHAEL_REPOSITORIES: [&str; 2] = ["Skyward_raphael", "Skyward_rapheal"];

/// The version of GitHub's API the answer is read as.
const API_VERSION: &str = "2022-11-28";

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
    /// The zip's own name, such as skyward-raphael-r8-b234.zip.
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
    pub fn raphael_build(&self) -> Option<NonZeroU64> {
        raphael_asset(&self.name).map(|(_, _, build)| build)
    }

    /// Where to download the zip from, in the order to try: the file's own
    /// short-lived address, where GitHub's API gave one, then the release's
    /// link on github.com, which some networks do not reach.
    pub fn sources(&self, located: Option<String>) -> Vec<String> {
        located.into_iter().chain([self.link.clone()]).collect()
    }
}

fn positive(digits: &str) -> Option<NonZeroU64> {
    if digits.len() > 10 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    digits.parse().ok()
}

fn raphael_asset(name: &str) -> Option<(UpdateChannel, NonZeroU64, NonZeroU64)> {
    let name = name.strip_prefix("skyward-raphael-")?.strip_suffix(".zip")?;
    if let Some(test) = name.strip_prefix("test") {
        let build = positive(test)?;
        return Some((UpdateChannel::Test, build, build));
    }
    let (revision, build) = name.strip_prefix('r')?.split_once("-b")?;
    Some((UpdateChannel::Stable, positive(revision)?, positive(build)?))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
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

fn asset_build(a: Asset) -> Result<Build> {
    let sha256 = a.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).with_context(|| format!("GitHub gives no SHA-256 of {}", a.name))?;
    ensure!(sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()), "invalid SHA-256 for {}", a.name);
    Ok(Build { sha256: sha256.to_lowercase(), name: a.name, url: a.url, link: a.browser_download_url, size: a.size })
}

fn raphael_candidate(release: Release, channel: UpdateChannel) -> Result<Option<ReleaseBuild>> {
    let Release { tag_name: tag, draft, prerelease, assets } = release;
    if draft || prerelease != (channel == UpdateChannel::Test) {
        return Ok(None);
    }
    let prefix = match channel {
        UpdateChannel::Stable => "r",
        UpdateChannel::Test => "test",
    };
    let revision = tag.strip_prefix('v').and_then(|tag| {
        let (base, suffix) = tag.split_once(".raphael.")?;
        semver::Version::parse(base).ok()?;
        positive(suffix.strip_prefix(prefix)?)
    });
    let mut candidates = assets.into_iter().filter_map(|asset| {
        let (asset_channel, asset_revision, build) = raphael_asset(&asset.name)?;
        (channel == asset_channel && revision == Some(asset_revision)).then_some((asset, asset_revision, build))
    });
    let Some((asset, revision, build)) = candidates.next() else {
        return Ok(None);
    };
    ensure!(candidates.next().is_none(), "multiple Raphael OTA packages for {tag}");
    Ok(Some(ReleaseBuild { tag, revision, build, asset }))
}

struct ReleaseBuild {
    tag: String,
    revision: NonZeroU64,
    build: NonZeroU64,
    asset: Asset,
}

fn newest_raphael(candidate: Option<ReleaseBuild>, channel: UpdateChannel, installed: NonZeroU64) -> Result<Newest> {
    let Some(ReleaseBuild { tag, revision, build, asset: a }) = candidate else {
        return Ok(Newest { version: String::new(), newer: false, build: None });
    };
    ensure!(a.size > 0 && a.size <= 65 * 1024 * 1024, "invalid Raphael OTA download size");
    let repository = RAPHAEL_REPOSITORIES.iter().copied().find(|repo| {
        let prefix = format!("https://api.github.com/repos/chen2940/{repo}/releases/assets/");
        a.url.strip_prefix(&prefix).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    }).context("invalid Raphael OTA asset API URL")?;
    ensure!(a.browser_download_url == format!("https://github.com/chen2940/{repository}/releases/download/{tag}/{}", a.name),
        "invalid Raphael OTA download URL");
    let version = match channel {
        UpdateChannel::Stable => format!("R{revision}"),
        UpdateChannel::Test => format!("test{revision}"),
    };
    Ok(Newest { version, newer: build > installed, build: Some(asset_build(a)?) })
}

fn latest_test_release(mut page: impl FnMut(usize) -> Result<Vec<Release>>) -> Result<Option<ReleaseBuild>> {
    let mut latest: Option<ReleaseBuild> = None;
    for index in 1.. {
        let releases = page(index)?;
        let last = releases.len() < RELEASES_PER_PAGE;
        for release in releases {
            let Some(candidate) = raphael_candidate(release, UpdateChannel::Test)? else { continue };
            if let Some(previous) = &latest {
                ensure!(candidate.build != previous.build || candidate.tag == previous.tag,
                    "multiple Raphael test releases use OTA build {}", candidate.build);
                if candidate.build <= previous.build {
                    continue;
                }
            }
            latest = Some(candidate);
        }
        if last {
            break;
        }
    }
    Ok(latest)
}

pub fn ask_raphael(agent: &ureq::Agent, running: &str, installed: NonZeroU64, channel: UpdateChannel) -> Result<Newest> {
    let endpoint = channel.endpoint();
    let candidate = match channel {
        UpdateChannel::Stable => {
            let answer = release_answer(agent, running, endpoint)?;
            raphael_candidate(serde_json::from_str(&answer).context("read GitHub's latest release")?, channel)?
        }
        UpdateChannel::Test => latest_test_release(|page| {
            let url = format!("{endpoint}?per_page={RELEASES_PER_PAGE}&page={page}");
            let answer = release_answer(agent, running, &url)?;
            serde_json::from_str(&answer).context("read GitHub's releases")
        })?,
    };
    newest_raphael(candidate, channel, installed)
}

fn release_answer(agent: &ureq::Agent, running: &str, url: &str) -> Result<String> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", format!("Skyward/{running}"))
        .call()
        .with_context(|| format!("ask {url}"))?;
    let status = response.status();
    let body = response.body_mut().read_to_string().with_context(|| format!("read the answer of {url}"))?;
    if !status.is_success() {
        bail!(refusal(status, &body));
    }
    Ok(body)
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
    fn raphael_accepts_only_the_new_asset_for_the_matching_release() {
        use serde_json::json;
        let tag = "v0.6.1.raphael.r8";
        let newest = |answer: &str, installed| {
            let release = serde_json::from_str(answer)?;
            newest_raphael(raphael_candidate(release, UpdateChannel::Stable)?, UpdateChannel::Stable, installed)
        };
        let answer = |assets| json!({"tag_name": tag, "draft": false, "prerelease": false, "assets": assets}).to_string();
        let asset = |name: &str| json!({"name": name, "size": 100,
            "url": "https://api.github.com/repos/chen2940/Skyward_raphael/releases/assets/42",
            "digest": format!("sha256:{}", "a".repeat(64)),
            "browser_download_url": format!("https://github.com/chen2940/Skyward_raphael/releases/download/{tag}/{name}")});
        let legacy = asset("skyward-v0.6.1.raphael.r8-raphael-dual-ota-b999.zip");
        let good = asset("skyward-raphael-r8-b234.zip");
        let matching = answer(json!([legacy, good]));
        for (installed, newer) in [(233, true), (234, false), (235, false)] {
            let n = newest(&matching, NonZeroU64::new(installed).unwrap()).unwrap();
            assert_eq!((n.version.as_str(), n.newer), ("R8", newer));
            assert_eq!(n.build.unwrap().raphael_build(), NonZeroU64::new(234));
        }
        let unrelated = answer(json!([legacy, asset("skyward-raphael-r7-b235.zip"), asset("skyward-raphael-r8-b0234.zip")]));
        assert!(newest(&unrelated, NonZeroU64::MIN).unwrap().build.is_none());
        let duplicate = answer(json!([good, asset("skyward-raphael-r8-b235.zip")]));
        assert!(newest(&duplicate, NonZeroU64::MIN).is_err());
        let mut foreign = good;
        foreign["url"] = "https://api.github.com/repos/else/Skyward_raphael/releases/assets/42".into();
        assert_eq!(newest(&answer(json!([foreign])), NonZeroU64::MIN).unwrap_err().to_string(), "invalid Raphael OTA asset API URL");

        let legacy_repo = answer(json!([asset("skyward-raphael-r8-b234.zip")])).replace("/Skyward_raphael/", "/Skyward_rapheal/");
        assert!(newest(&legacy_repo, NonZeroU64::MIN).unwrap().newer);
    }

    #[test]
    fn test_channel_chooses_highest_matching_public_prerelease_across_pages() {
        use serde_json::json;
        let release = |base: &str, revision: u64, asset_build: u64, draft, prerelease| {
            let tag = format!("v{base}.raphael.test{revision}");
            let name = format!("skyward-raphael-test{asset_build}.zip");
            serde_json::from_value::<Release>(json!({
                "tag_name": tag, "draft": draft, "prerelease": prerelease,
                "assets": [{"name": name, "size": 100,
                    "url": "https://api.github.com/repos/chen2940/Skyward_raphael/releases/assets/42",
                    "digest": format!("sha256:{}", "a".repeat(64)),
                    "browser_download_url": format!("https://github.com/chen2940/Skyward_raphael/releases/download/{tag}/{name}")}]
            })).unwrap()
        };
        let matching = || release("0.6.1", 351, 351, false, true);
        let candidate = latest_test_release(|page| Ok(match page {
            1 => {
                let mut entries = vec![release("0.6.1", 352, 352, true, true), release("0.6.1", 353, 353, false, false)];
                entries.extend((entries.len()..RELEASES_PER_PAGE).map(|_| release("0.6.1", 350, 350, false, true)));
                entries
            }
            2 => vec![release("0.6.1", 355, 356, false, true), matching()],
            _ => panic!("the second page is the last"),
        })).unwrap();
        let newest = newest_raphael(candidate, UpdateChannel::Test, NonZeroU64::new(350).unwrap()).unwrap();
        assert_eq!(newest.version, "test351");
        assert!(newest.newer);
        assert_eq!(newest.build.unwrap().raphael_build(), NonZeroU64::new(351));
        assert!(raphael_candidate(matching(), UpdateChannel::Stable).unwrap().is_none());
        let installed = NonZeroU64::new(351).unwrap();
        let candidate = raphael_candidate(matching(), UpdateChannel::Test).unwrap();
        assert!(!newest_raphael(candidate, UpdateChannel::Test, installed).unwrap().newer);
    }

    /// A server on this computer that answers one request with `answer`,
    /// and gives the request it had.
    fn server(answer: String) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/repos/chen2940/Skyward_raphael/releases/assets/42", listener.local_addr().unwrap());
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
}
