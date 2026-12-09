use anyhow::{Context, Result, bail, ensure};
use ring::{digest, signature};
use serde_json::Value;
use std::{collections::HashSet, fs::{self, File, OpenOptions, Permissions}, io::{self, Read}, os::unix::fs::{OpenOptionsExt, PermissionsExt}, path::{Path, PathBuf}};

mod catalog;
#[cfg(target_os = "android")]
pub use catalog::{Catalog, DIRECTORY};

#[cfg(any(target_os = "android", test))]
mod session;
#[cfg(target_os = "android")]
pub use session::Session;

#[cfg(any(target_os = "android", test))]
pub mod browser;

const LIMIT: u64 = 128 << 20;
const BROWSER_EXPANDED_LIMIT: u64 = 256 << 20;
const MANIFEST_LIMIT: u64 = 64 << 10;
const KEY: &str = "16ee367dd2d7ae19a0d162fb7166e0f7692de0ed28794d445eedad086e4873e9";
const EXEC: &str = "usr/bin/aera-plugin";
const BROWSER_EXEC: &str = "usr/bin/aera-browser-worker";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind { Ui, Browser }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: Kind,
    download_storage: bool,
    manifest_hash: [u8; 32],
    payload_hash: [u8; 32],
    expanded_hash: [u8; 32],
    packed: u64,
    expanded: u64,
    members: u64,
}

fn hex<const SIZE: usize>(text: &str) -> Result<[u8; SIZE]> {
    ensure!(text.len() == SIZE * 2 && text.bytes().all(|byte| byte.is_ascii_hexdigit()), "invalid hex field");
    let mut out = [0; SIZE];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)?;
    }
    Ok(out)
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    digest::digest(&digest::SHA256, bytes).as_ref().try_into().unwrap()
}

fn verify(manifest: &[u8], signed: &[u8], key: &[u8]) -> Result<()> {
    let signed = hex::<64>(std::str::from_utf8(signed)?.trim())?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key).verify(manifest, &signed)
        .map_err(|_| anyhow::anyhow!("AERA manifest signature is not trusted"))
}

fn parse(manifest: &[u8]) -> Result<Plugin> {
    let value: Value = serde_json::from_slice(manifest)?;
    let text = |key| value[key].as_str().filter(|value| !value.is_empty()).with_context(|| format!("missing {key}"));
    let number = |key| value[key].as_u64().with_context(|| format!("missing {key}"));
    let permissions = value["permissions"].as_array().context("missing permissions")?;
    let (id, name, version) = (text("id")?, text("name")?, text("version")?);
    let permits = |permission| permissions.iter().any(|item| item.as_str() == Some(permission));
    ensure!(number("schema")? == 1 && text("payload")? == "runtime.xz", "unsupported AERA package schema");
    let kind = match (text("type")?, text("entry")?, number("min_host_api")?) {
        ("ui-runtime", "main", 2) if number("protocol_version")? == 2 && text("executable")? == EXEC
            && permits("display") && permits("touch-input") => Kind::Ui,
        ("browser-runtime", "browser", 1) if id == "browser" && permits("network") && permits("display") => Kind::Browser,
        _ => bail!("unsupported AERA runtime"),
    };
    ensure!((2..=64).contains(&id.len()) && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')), "invalid plugin ID");
    ensure!(name.len() <= 192 && version.len() <= 64 && [name, version].into_iter().all(|label| !label.chars().any(char::is_control)), "invalid plugin label");
    let (packed, expanded, members) = (number("payload_size")?, number("expanded_size")?, number("member_count")?);
    let expanded_limit = if kind == Kind::Browser { BROWSER_EXPANDED_LIMIT } else { LIMIT };
    ensure!((1..=LIMIT).contains(&packed) && (12..=expanded_limit).contains(&expanded) && (1..=4096).contains(&members), "AERA runtime exceeds host limits");
    Ok(Plugin { id: id.into(), name: name.into(), version: version.into(), kind,
        download_storage: kind == Kind::Browser && permits("download-storage"), manifest_hash: hash(manifest),
        payload_hash: hex(text("payload_sha256")?)?, expanded_hash: hex(text("expanded_sha256")?)?, packed, expanded, members })
}

fn read_member(zip: &mut zip::ZipArchive<File>, name: &str, limit: u64) -> Result<Vec<u8>> {
    let member = zip.by_name(name)?;
    ensure!(member.is_file() && !member.is_symlink() && member.size() <= limit, "invalid package member {name}");
    let mut bytes = Vec::new();
    member.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "oversized package member {name}");
    Ok(bytes)
}

pub struct Package { zip: zip::ZipArchive<File>, pub plugin: Plugin }

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
        let meta = file.metadata()?;
        ensure!(meta.is_file() && meta.len() <= LIMIT + (1 << 20), "invalid AERA package file");
        let mut zip = zip::ZipArchive::new(file)?;
        ensure!(zip.len() == 3 && zip.file_names().count() == 3, "unexpected AERA package members");
        let manifest = read_member(&mut zip, "plugin.json", MANIFEST_LIMIT)?;
        let signed = read_member(&mut zip, "plugin.json.sig", 4096)?;
        verify(&manifest, &signed, &hex::<32>(KEY)?)?;
        let plugin = parse(&manifest)?;
        Ok(Self { zip, plugin })
    }

    pub fn stage(&mut self, root: &Path) -> Result<PathBuf> {
        let packed = read_member(&mut self.zip, "runtime.xz", self.plugin.packed)?;
        ensure!(packed.len() as u64 == self.plugin.packed && hash(&packed) == self.plugin.payload_hash, "signed AERA runtime does not match payload");
        let stream = liblzma::stream::Stream::new_stream_decoder(LIMIT, 0)?;
        let decoder = liblzma::bufread::XzDecoder::new_stream(packed.as_slice(), stream);
        let mut reader = DigestReader { inner: decoder.take(self.plugin.expanded), digest: digest::Context::new(&digest::SHA256), bytes: 0 };
        let entry = unpack(root, &mut reader, self.plugin.members, self.plugin.kind)?;
        let mut extra = [0];
        ensure!(reader.bytes == self.plugin.expanded && reader.inner.into_inner().read(&mut extra)? == 0
            && reader.digest.finish().as_ref() == self.plugin.expanded_hash, "expanded AERA runtime does not match signed manifest");
        Ok(entry)
    }
}

struct DigestReader<T> { inner: T, digest: digest::Context, bytes: u64 }

impl<T: Read> Read for DigestReader<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.digest.update(&buffer[..read]);
        self.bytes += read as u64;
        Ok(read)
    }
}

fn field<const N: usize>(reader: &mut impl Read) -> Result<[u8; N]> {
    let mut buffer = [0; N];
    reader.read_exact(&mut buffer).context("truncated AERA runtime")?;
    Ok(buffer)
}

fn path_safe(name: &str) -> bool {
    !name.split('/').any(|part| matches!(part, "" | "." | "..") || part.contains('\\') || part.chars().any(char::is_control))
}

fn unpack(root: &Path, reader: &mut impl Read, members: u64, kind: Kind) -> Result<PathBuf> {
    ensure!(&field::<8>(reader)? == b"AERAWEB1", "unknown AERA runtime format");
    let count = u32::from_le_bytes(field(reader)?);
    ensure!(u64::from(count) == members, "AERA member count mismatch");
    let exec = if kind == Kind::Browser { BROWSER_EXEC } else { EXEC };
    let mut offset = 12_u64;
    let mut names = HashSet::new();
    let mut files = HashSet::new();
    let mut aliases = Vec::new();
    let mut directories = HashSet::new();
    let mut prepare_parent = |path: &Path| -> Result<()> {
        let parent = path.parent().context("no member parent")?;
        fs::create_dir_all(parent)?;
        if kind == Kind::Browser {
            for directory in parent.ancestors().take_while(|path| *path != root) {
                if directories.insert(directory.to_owned()) {
                    fs::set_permissions(directory, Permissions::from_mode(0o755))?;
                }
            }
        }
        Ok(())
    };
    for _ in 0..count {
        let length = u16::from_le_bytes(field(reader)?);
        let mode = u16::from_le_bytes(field(reader)?);
        let size = u64::from_le_bytes(field(reader)?);
        ensure!((1..240).contains(&length) && (matches!(mode, 0o644 | 0o755) || (mode == 0 && kind == Kind::Browser)) && size <= BROWSER_EXPANDED_LIMIT, "invalid AERA file record");
        let mut name = vec![0; usize::from(length)];
        reader.read_exact(&mut name)?;
        let name = String::from_utf8(name)?;
        ensure!(path_safe(&name) && names.insert(name.clone()), "unsafe or duplicate AERA member path");
        offset += 12 + u64::from(length);
        let padding = (4 - offset % 4) % 4;
        let mut pad = [0; 3];
        reader.read_exact(&mut pad[..padding as usize])?;
        ensure!(pad == [0; 3], "invalid AERA record padding");
        offset += padding + size;
        if mode == 0 {
            ensure!((1..240).contains(&size) && name != exec, "invalid AERA file alias");
            let mut target = vec![0; size as usize];
            reader.read_exact(&mut target)?;
            aliases.push((name, String::from_utf8(target)?));
            continue;
        }
        let path = root.join(&name);
        prepare_parent(&path)?;
        let mut file = OpenOptions::new().write(true).create_new(true).mode(u32::from(mode)).open(path)?;
        let mut body = reader.take(size);
        if name == exec {
            let head = field::<20>(&mut body)?;
            ensure!(mode == 0o755 && head.starts_with(b"\x7fELF\x02\x01\x01") && head[18..20] == [183, 0], "expected an ARM64 ELF executable");
            io::copy(&mut head.as_slice(), &mut file)?;
        }
        io::copy(&mut body, &mut file)?;
        ensure!(body.limit() == 0, "truncated AERA file body");
        if kind == Kind::Browser { file.set_permissions(Permissions::from_mode(u32::from(mode)))?; }
        files.insert(name);
    }
    ensure!(files.contains(exec), "AERA runtime lacks its exact executable");
    for (name, target) in aliases {
        ensure!(files.contains(&target), "AERA alias must target an extracted regular file");
        let path = root.join(name);
        prepare_parent(&path)?;
        fs::hard_link(root.join(target), path)?;
    }
    Ok(root.join(exec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_checks_exact_bytes() -> Result<()> {
        use ring::{rand::SystemRandom, signature::{Ed25519KeyPair, KeyPair}};
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let signer = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let text = b"{\"schema\":1}";
        let signed = ::hex::encode(signer.sign(text));
        verify(text, signed.as_bytes(), signer.public_key().as_ref())?;
        assert!(verify(b"{}", signed.as_bytes(), signer.public_key().as_ref()).is_err());
        assert!(verify(text, signed.as_bytes(), &hex::<32>(KEY)?).is_err());
        Ok(())
    }

    #[test]
    fn extraction_rejects_traversal_and_accepts_a_bounded_arm64_runtime() -> Result<()> {
        let root = tempfile::tempdir()?;
        let make = |name: &str| {
            let mut payload = b"AERAWEB1\x01\0\0\0".to_vec();
            let mut elf = [0; 64];
            elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            elf[18] = 183;
            payload.extend((name.len() as u16).to_le_bytes());
            payload.extend(0o755_u16.to_le_bytes());
            payload.extend((elf.len() as u64).to_le_bytes());
            payload.extend(name.as_bytes());
            payload.resize(payload.len().next_multiple_of(4), 0);
            payload.extend(elf);
            payload
        };
        assert!(unpack(root.path(), &mut make("../bad").as_slice(), 1, Kind::Ui).is_err());
        assert_eq!(unpack(root.path(), &mut make(EXEC).as_slice(), 1, Kind::Ui)?, root.path().join(EXEC));
        assert!(unpack(root.path(), &mut make(EXEC).as_slice(), 1, Kind::Ui).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "set SKYWARD_AERA_FIXTURE to a signed official .aerap package"]
    fn official_package_fixture() -> Result<()> {
        let path = std::env::var_os("SKYWARD_AERA_FIXTURE").context("missing official package fixture")?;
        let mut package = Package::open(Path::new(&path))?;
        let root = tempfile::Builder::new().permissions(Permissions::from_mode(0o700)).tempdir()?;
        let entry = package.stage(root.path())?;
        assert!(entry.is_file());
        if package.plugin.kind == Kind::Browser {
            assert_eq!(root.path().metadata()?.permissions().mode() & 0o777, 0o700);
            assert_eq!(entry.metadata()?.permissions().mode() & 0o777, 0o755);
            for directory in entry.parent().unwrap().ancestors().take_while(|path| *path != root.path()) {
                assert_eq!(directory.metadata()?.permissions().mode() & 0o777, 0o755);
            }
        }
        Ok(())
    }
}
