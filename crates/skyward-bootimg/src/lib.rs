//! Android boot images with header version 1, 3 or 4, and the newc archives
//! their ramdisks are: read, changed and written again, by the image packer
//! on a computer and by the recovery on the phone.

mod image;
mod kernel;
mod ramdisk;
mod secondary;

pub use image::BootImage;
pub use kernel::{compress_large_uncompressed_kernel, kernel_reader, kernel_release, patch_dt_fstab, patch_skip_initramfs};
pub use ramdisk::{lz4_legacy, Entry, Ramdisk};
pub use secondary::{dt_fstab, first_stage_fstab, secondary_boot, secondary_vbmeta};
