//! Access to NTFS volumes behind one interface.
//!
//! * Windows: the system driver, through `std::fs`.
//! * macOS (and Linux, for tests): the bundled ntfs-3g library working
//!   directly on the partition, with no kernel extension.

mod error;
mod ops;
mod volume;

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
pub use native::NativeVolume;
pub use ops::{delete, export, import, Control, Conflict, Progress};
pub use platform::{eject, hand_back, list_drives, open_drive};
#[cfg(unix)]
pub use raw::RawVolume;
pub use volume::{join, Drive, Entry, Kind, OpenMode, Volume, VolumeInfo};
