//! Access to NTFS volumes behind one interface.
//!
//! * Windows: the system driver, through `std::fs`.
//! * macOS (and Linux, for tests): the bundled ntfs-3g library working
//!   directly on the partition, with no kernel extension. On macOS the volume
//!   is then served to Finder by a small file server inside this process.

mod error;
#[cfg(all(unix, feature = "faults"))]
mod faults;
#[cfg(unix)]
mod log;
mod ops;
mod volume;

#[cfg(target_os = "macos")]
mod claim;
#[cfg(target_os = "macos")]
mod mount;
#[cfg(unix)]
mod nfs;
#[cfg(unix)]
mod raw;
#[cfg(any(target_os = "macos", all(unix, test)))]
mod fd_passing;
mod native;

#[cfg(target_os = "macos")]
#[path = "platform_macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "platform_windows.rs"]
mod platform;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "platform_linux.rs"]
mod platform;

pub use error::{Error, Result};
#[cfg(all(unix, feature = "faults"))]
pub use faults::Access;
#[cfg(all(target_os = "macos", feature = "faults"))]
pub use mount::show_in_finder;
pub use native::NativeVolume;
pub use ops::{delete, export, import, Control, Conflict, Progress};
pub use platform::{eject, hand_back, list_drives, open_drive};
#[cfg(unix)]
pub use nfs::Server;
#[cfg(unix)]
pub use raw::{Node, RawVolume, Ref, Ticks};
pub use volume::{join, Drive, Entry, Kind, OpenMode, Volume, VolumeInfo};
