mod host;

use anyhow::{Result, ensure};
use skyward_block::mount;
use std::path::Path;

pub use host::Host;

pub fn mounted_host() -> Result<Host<'static>> {
    let shared = Path::new(skyward_crypto::data::SDCARD);
    let data = Path::new(skyward_crypto::data::MOUNT);
    ensure!(mount::is_mount_point(shared)? && mount::is_mount_point(data)?, "internal storage is not mounted");
    Ok(Host::new(shared, data))
}
