//! Read the installed manager's APK manifest without running Android code.
use std::{fs, io::{Read, Seek}, path::Path};

const APK_LIMIT: u64 = 64 << 20;
const MANIFEST_LIMIT: u64 = 256 << 10;
const PACKAGES: [(&str, &str); 4] = [
    ("me.weishu.kernelsu", "KernelSU"),
    ("com.rifsxd.ksunext", "KernelSU Next"),
    ("com.sukisu.ultra", "SukiSU Ultra"),
    ("com.rsuntk.kernelsu", "KernelSU (rsuntk)"),
];

fn at(bytes: &[u8], offset: usize, len: usize) -> Option<&[u8]> {
    bytes.get(offset..offset.checked_add(len)?)
}
fn u16_at(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u16::from_le_bytes(at(bytes, offset, 2)?.try_into().ok()?) as usize)
}
fn u32_at(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(at(bytes, offset, 4)?.try_into().ok()?) as usize)
}

// Strings in binary Android XML may be encoded as UTF-8 or UTF-16.
fn xml_string(pool: &[u8], index: usize) -> Option<String> {
    if u16_at(pool, 2)? < 28 || index >= u32_at(pool, 8)? { return None; }
    let index = u16_at(pool, 2)?.checked_add(index.checked_mul(4)?)?;
    let start = u32_at(pool, 20)?.checked_add(u32_at(pool, index)?)?;
    let text = pool.get(start..)?;
    if u32_at(pool, 16)? & 0x100 != 0 {
        fn length(bytes: &[u8]) -> Option<(usize, &[u8])> {
            let first = *bytes.first()? as usize;
            if first < 128 { Some((first, bytes.get(1..)?)) }
            else { Some((((first & 127) << 8) | *bytes.get(1)? as usize, bytes.get(2..)?)) }
        }
        let (_, rest) = length(text)?;
        let (count, chars) = length(rest)?;
        if count > 256 || *chars.get(count)? != 0 { return None; }
        Some(std::str::from_utf8(chars.get(..count)?).ok()?.to_owned())
    } else {
        let count = u16_at(text, 0)?;
        if count > 256 || u16_at(text, 2 + count * 2)? != 0 { return None; }
        let chars: Vec<_> = at(text, 2, count * 2)?.chunks_exact(2)
            .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]])).collect();
        String::from_utf16(&chars).ok()
    }
}

fn apk_version(reader: impl Read + Seek, expected: &str) -> Option<String> {
    let mut zip = zip::ZipArchive::new(reader).ok()?;
    let mut manifest = Vec::new();
    zip.by_name("AndroidManifest.xml").ok()?.take(MANIFEST_LIMIT + 1).read_to_end(&mut manifest).ok()?;
    if manifest.len() as u64 > MANIFEST_LIMIT { return None; }
    manifest_version(&manifest, expected)
}

fn manifest_version(manifest: &[u8], expected: &str) -> Option<String> {
    let start = u16_at(manifest, 2)?;
    if start < 8 || u16_at(manifest, 0)? != 3 { return None; }
    let mut xml = manifest.get(start..u32_at(manifest, 4)?)?;
    let mut pool = None;
    while !xml.is_empty() {
        let header = u16_at(xml, 2)?;
        let size = u32_at(xml, 4)?;
        if header < 8 || size < header { return None; }
        let chunk = xml.get(..size)?;
        match u16_at(chunk, 0)? {
            1 => pool = Some(chunk),
            0x0102 => return manifest_element(pool?, chunk.get(header..)?, expected),
            _ => (),
        }
        xml = xml.get(size..)?;
    }
    None
}

fn manifest_element(pool: &[u8], element: &[u8], expected: &str) -> Option<String> {
    if xml_string(pool, u32_at(element, 4)?)? != "manifest" { return None; }
    let index = u16_at(element, 8)?;
    let stride = u16_at(element, 10)?;
    if index < 20 || stride < 20 { return None; }
    let (mut package, mut version) = (None, None);
    for i in 0..u16_at(element, 12)? {
        let attr = at(element, index.checked_add(i.checked_mul(stride)?)?, 20)?;
        let Some(name) = xml_string(pool, u32_at(attr, 4)?) else { continue };
        let namespace = u32_at(attr, 0)?;
        let value = || xml_string(pool, u32_at(attr, 16)?);
        if name == "package" && namespace == u32::MAX as usize {
            package = xml_string(pool, u32_at(attr, 8)?).or_else(|| (attr[15] == 3).then(value).flatten());
        } else if name == "versionName" && attr[15] == 3
            && xml_string(pool, namespace).as_deref() == Some("http://schemas.android.com/apk/res/android")
        {
            version = value().filter(|v| version_text(v));
        }
    }
    (package.as_deref() == Some(expected)).then_some(version).flatten()
}

fn version_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= 48 && text.bytes().any(|b| b.is_ascii_digit())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+- ".contains(&b))
}

/// A loadable module may declare a version. Neither its ABI nor its build hash is a version.
pub(super) fn module_version(elf: &[u8]) -> Option<String> {
    if !elf.starts_with(b"\x7fELF\x02\x01\x01") || u16_at(elf, 16)? != 1 || u16_at(elf, 18)? != 183 { return None; }
    let word = |bytes, offset| -> Option<usize> {
        u64::from_le_bytes(at(bytes, offset, 8)?.try_into().ok()?).try_into().ok()
    };
    let table = word(elf, 40)?;
    let count = u16_at(elf, 60)?;
    let strings = u16_at(elf, 62)?;
    if u16_at(elf, 58)? != 64 || strings >= count || count > 4096 { return None; }
    let section = |i: usize| at(elf, table.checked_add(i * 64)?, 64);
    let data = |header| at(elf, word(header, 24)?, word(header, 32)?);
    let names = data(section(strings)?)?;
    for header in (0..count).filter_map(section) {
        let name = names.get(u32_at(header, 0)?..)?.split(|&b| b == 0).next()?;
        if name != b".modinfo" { continue; }
        let field = data(header)?.split(|&b| b == 0).find_map(|line| line.strip_prefix(b"version="))?;
        return std::str::from_utf8(field).ok().filter(|v| version_text(v)).map(str::to_owned);
    }
    None
}

pub(super) fn managers(apps: &Path) -> Vec<String> {
    use std::collections::BTreeMap;
    let direct = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let mut found = BTreeMap::<_, Option<String>>::new();
    let mut read = |path: &Path| {
        let Some(folder) = path.file_name().and_then(|name| name.to_str()) else { return; };
        for (package, label) in PACKAGES {
            if !folder.strip_prefix(package).is_some_and(|tail| tail.starts_with('-')) { continue; }
            let path = path.join("base.apk");
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= APK_LIMIT) { continue; }
            if let Some(version) = fs::File::open(path).ok().and_then(|file| apk_version(file, package)) {
                found.entry(label).and_modify(|earlier| {
                    if earlier.as_ref() != Some(&version) { *earlier = None; }
                }).or_insert(Some(version));
            }
        }
    };
    if direct(apps) {
        for outer in fs::read_dir(apps).into_iter().flatten().flatten().take(4096) {
            let path = outer.path();
            if !direct(&path) { continue; }
            if outer.file_name().as_encoded_bytes().starts_with(b"~~") {
                for inner in fs::read_dir(path).into_iter().flatten().flatten().take(64) {
                    let path = inner.path();
                    if direct(&path) { read(&path); }
                }
            } else {
                read(&path);
            }
        }
    }
    found.into_iter().filter_map(|(label, version)| version.map(|v| format!("{label} {v}"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_version_does_not_use_the_kernel_abi() {
        // Three ELF64 section headers: null, string table and .modinfo.
        let mut elf = vec![0; 256];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16] = 1;
        elf[18] = 183;
        elf[40] = 64;
        elf[58] = 64;
        elf[60] = 3;
        elf[62] = 1;
        let names = b"\0.modinfo\0";
        let info = b"vermagic=5.15.0\0srcversion=12345\0version=3.1.0\0";
        elf[152..160].copy_from_slice(&256_u64.to_le_bytes());
        elf[160] = names.len() as u8;
        elf[192] = 1;
        elf[216..224].copy_from_slice(&(256 + names.len() as u64).to_le_bytes());
        elf[224] = info.len() as u8;
        elf.extend_from_slice(names);
        elf.extend_from_slice(info);
        assert_eq!(module_version(&elf).as_deref(), Some("3.1.0"));
        *elf.last_mut().unwrap() = b'x';
        elf[224] = b"vermagic=5.15.0\0srcversion=12345\0".len() as u8;
        assert_eq!(module_version(&elf), None);
    }

    #[test]
    #[ignore = "requires a real manager APK in SKYWARD_KSU_APK"]
    fn reads_sukisu_manager_fixture() {
        let path = std::env::var_os("SKYWARD_KSU_APK").unwrap();
        let version = apk_version(fs::File::open(&path).unwrap(), "com.sukisu.ultra").expect("manager version");
        println!("SukiSU Ultra {version}");
        assert_eq!(apk_version(fs::File::open(&path).unwrap(), "me.weishu.kernelsu"), None);
        let apps = tempfile::tempdir().unwrap();
        let app = apps.path().join("~~test/com.sukisu.ultra-test");
        fs::create_dir_all(&app).unwrap();
        fs::copy(&path, app.join("base.apk")).unwrap();
        assert_eq!(managers(apps.path()), [format!("SukiSU Ultra {version}")]);
    }
}
