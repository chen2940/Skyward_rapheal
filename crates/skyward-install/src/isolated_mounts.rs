//! Which mounts an isolated installer loses, read from mountinfo.

/// Decode the octal escapes the kernel writes into mountinfo paths.
pub(crate) fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' && at + 3 < bytes.len() && bytes[at + 1..at + 4].iter().all(|byte| (b'0'..=b'7').contains(byte)) {
            out.push((bytes[at + 1] - b'0') * 64 + (bytes[at + 2] - b'0') * 8 + (bytes[at + 3] - b'0'));
            at += 4;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Mount points backed by block devices: Data and its shared storage views,
/// Cache, Metadata, the installed ROM, firmware and USB drives. The
/// installer sees only the partitions it is given, so these go. The root,
/// /tmp and the kernel's own filesystems stay.
pub(crate) fn block_mounts(mountinfo: &str) -> Vec<String> {
    let mut points = Vec::new();
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else { continue };
        let Some(point) = head.split_whitespace().nth(4) else { continue };
        let Some(source) = tail.split_whitespace().nth(1) else { continue };
        let point = unescape(point);
        let kept = point == "/" || ["/tmp", "/dev", "/proc", "/sys"].iter().any(|kept| {
            point == *kept || point.starts_with(&format!("{kept}/"))
        });
        if !kept && source.starts_with("/dev/block/") && !points.contains(&point) {
            points.push(point);
        }
    }
    points.sort_by_key(|point| std::cmp::Reverse(point.matches('/').count()));
    points
}

#[test]
#[cfg(test)]
fn installer_view_detaches_block_mounts_but_keeps_its_own_ground() {
    let info = "\
20 1 0:2 / / rw - rootfs rootfs rw
21 20 0:20 / /tmp rw - tmpfs tmpfs rw
22 20 0:5 / /dev rw - tmpfs tmpfs rw
30 20 253:5 / /data rw - ext4 /dev/block/dm-5 rw
31 20 253:5 /media/0 /sdcard rw - ext4 /dev/block/dm-5 rw
32 30 8:20 / /data/my\\040drive rw - vfat /dev/block/sdg1 rw
33 20 0:40 / /sideload rw - fuse /dev/fuse rw
34 20 259:10 / /vendor/firmware_mnt ro - vfat /dev/block/sde4 ro
35 20 259:2 / /cache rw - ext4 /dev/block/sda5 rw";
    assert_eq!(block_mounts(info), ["/data/my drive", "/vendor/firmware_mnt", "/data", "/sdcard", "/cache"]);
}

