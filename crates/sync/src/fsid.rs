//! File identity and cloud-placeholder attributes.
//!
//! * Identity = `(volume serial, 128-bit FILE_ID_INFO.FileId)` (docs/00 §0.A "file IDs"). It is what
//!   rename detection matches on, so a rename keeps `file_id` and therefore chunk IDs. FAT/exFAT
//!   volumes that refuse `FileIdInfo` fall back to the 64-bit `nFileIndex` of
//!   `GetFileInformationByHandle` (zero-extended).
//! * The handle is opened with `FILE_READ_ATTRIBUTES` only, never data access, so an online-only
//!   OneDrive file is not downloaded by being identified.
//! * The catalog stores the **full 64-bit** `FILE_ID_INFO.VolumeSerialNumber` (catalog V3; ReFS
//!   serials use all 64 bits). Catalogs written before V3 hold the low 32 bits; the reconciler
//!   upgrades them in place (`folders::upgrade_volume_serial`).
//! * [`drive_kind`]: `GetDriveTypeW` on the root's drive, so mapped network drive letters are
//!   recognised (not only UNC paths). Network roots are reconcile-only (no watcher).
//!
//! **Reviewed-unsafe module** (workspace lint `unsafe_code = "deny"` is lifted here only): two
//! Win32 calls on an owned handle with correctly sized, zero-initialised out-structs, and
//! `GetDriveTypeW` on a NUL-terminated UTF-16 buffer we own. On macOS: `getfsstat(MNT_NOWAIT)`
//! into a zero-initialised `statfs` buffer we own and size (drive kind).
//!
//! macOS: identity = `(volume id, st_ino)`; online-only = `SF_DATALESS` (iCloud Drive / File
//! Provider placeholders), read from `lstat` flags, which never downloads the file. The volume id
//! is the volume's UUID (`getattrlist` `ATTR_VOL_UUID` on its mount point), folded to 64 bits with
//! the top bit set ([`MAC_VOLUME_ID_BIT`]); not `st_dev`, which is handed out as volumes mount
//! and can differ after a restart (a folder then looked like it had moved to another drive and
//! stayed "unavailable" for good). Catalogs that stored `st_dev` are upgraded in place by the
//! reconciler. Reviewed-unsafe on macOS also: `statfs` and `getattrlist` into zero-initialised
//! out-structs we own and size, with NUL-terminated paths we own.

use std::io;
use std::path::Path;

/// macOS: set in every volume id taken from a volume UUID (or the mount source), never in an
/// `st_dev` (a 32-bit `dev_t`) stored by earlier builds, so the reconciler can tell them apart.
pub const MAC_VOLUME_ID_BIT: u64 = 1 << 63;

/// Identity of a file on its volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// Volume serial number, all 64 bits (catalog `volume_serial`).
    pub volume_serial: u64,
    /// `FILE_ID_INFO.FileId` (catalog `ntfs_file_id`).
    pub file_id: [u8; 16],
}

/// `FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
pub const ONLINE_ONLY_ATTRS: u32 = 0x0000_1000 | 0x0004_0000 | 0x0040_0000;

/// Whether the metadata describes an online-only (cloud placeholder) file that reading would
/// download.
pub fn is_online_only(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & ONLINE_ONLY_ATTRS != 0
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        md.st_flags() & SF_DATALESS != 0
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = md;
        false
    }
}

/// `<sys/stat.h>` `SF_DATALESS`: an iCloud Drive / File Provider placeholder whose contents are
/// not on this Mac; opening it for reading downloads it.
#[cfg(target_os = "macos")]
pub const SF_DATALESS: u32 = 0x4000_0000;

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    use super::FileIdentity;

    pub fn identity(path: &Path) -> io::Result<FileIdentity> {
        let f = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            // Needed to open directories (folder roots); harmless for files.
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let h = f.as_raw_handle();
        // SAFETY: `h` is a valid handle owned by `f` for the duration of the calls; the out
        // structs are plain-old-data, zero-initialised and passed with their exact size.
        let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
        let size = u32::try_from(std::mem::size_of::<FILE_ID_INFO>()).unwrap_or(u32::MAX);
        let ok =
            unsafe { GetFileInformationByHandleEx(h, FileIdInfo, (&raw mut info).cast(), size) };
        if ok != 0 {
            return Ok(FileIdentity {
                volume_serial: info.VolumeSerialNumber,
                file_id: info.FileId.Identifier,
            });
        }
        // FAT/exFAT and some network file systems: 64-bit index only.
        let mut bh: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        let ok = unsafe { GetFileInformationByHandle(h, &raw mut bh) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let idx = (u64::from(bh.nFileIndexHigh) << 32) | u64::from(bh.nFileIndexLow);
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&idx.to_le_bytes());
        Ok(FileIdentity {
            volume_serial: u64::from(bh.dwVolumeSerialNumber),
            file_id,
        })
    }

    /// `GetDriveTypeW` for the drive letter of `root` (`C:\…` or `\\?\C:\…`).
    pub fn drive_type(root: &Path) -> Option<u32> {
        let s = root.as_os_str().to_string_lossy();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let b = s.as_bytes();
        if b.len() < 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
            return None;
        }
        let wide: Vec<u16> = [u16::from(b[0]), u16::from(b':'), u16::from(b'\\'), 0].to_vec();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string ("X:\") that outlives the call; the
        // function only reads it.
        Some(unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide.as_ptr()) })
    }
}

#[cfg(not(windows))]
mod imp {
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::FileIdentity;

    pub fn identity(path: &Path) -> io::Result<FileIdentity> {
        let md = std::fs::metadata(path)?;
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&md.ino().to_le_bytes());
        #[cfg(target_os = "macos")]
        let volume_serial = mac_volume::id(path, md.dev());
        #[cfg(not(target_os = "macos"))]
        let volume_serial = md.dev();
        Ok(FileIdentity {
            volume_serial,
            file_id,
        })
    }

    /// The volume id of macOS identities (see the module docs).
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    pub(super) mod mac_volume {
        use std::collections::HashMap;
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};

        use super::super::MAC_VOLUME_ID_BIT;

        /// `st_dev` is stable while a volume stays mounted, so the id is looked up once per
        /// device and minute, not once per file of a scan; the minute bounds how long a device
        /// number reused by another volume could map to the old one.
        const CACHE_TTL: Duration = Duration::from_secs(60);

        pub fn id(path: &Path, dev: u64) -> u64 {
            static CACHE: OnceLock<Mutex<HashMap<u64, (u64, Instant)>>> = OnceLock::new();
            let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            let lock = || {
                cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            };
            if let Some((v, at)) = lock().get(&dev).copied()
                && at.elapsed() < CACHE_TTL
            {
                return v;
            }
            let v = lookup(path).unwrap_or(dev);
            lock().insert(dev, (v, Instant::now()));
            v
        }

        fn text(b: &[libc::c_char]) -> Vec<u8> {
            b.iter()
                .map(|c| c.to_ne_bytes()[0])
                .take_while(|c| *c != 0)
                .collect()
        }

        /// The volume UUID; for a volume without one (some network file systems), where it is
        /// mounted from (`//user@server/share`) and its type, which a restart does not change.
        fn lookup(path: &Path) -> Option<u64> {
            let c = CString::new(path.as_os_str().as_bytes()).ok()?;
            // SAFETY: an all-zero statfs is a valid value.
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c` is NUL-terminated and `st` is writable; both outlive the call.
            if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
                return None;
            }
            if let Some(u) = volume_uuid(&text(&st.f_mntonname))
                && u != [0u8; 16]
            {
                return Some(from_uuid(&u));
            }
            let mut key = text(&st.f_mntfromname);
            key.push(0);
            key.extend(text(&st.f_fstypename));
            Some(fnv1a(&key) | MAC_VOLUME_ID_BIT)
        }

        /// `ATTR_VOL_UUID` of the volume mounted at `mount_point` (volume attributes are only
        /// answered for a volume's root).
        fn volume_uuid(mount_point: &[u8]) -> Option<[u8; 16]> {
            #[repr(C)]
            struct Buf {
                length: u32,
                uuid: [u8; 16],
            }
            let c = CString::new(mount_point).ok()?;
            // SAFETY: an all-zero attrlist is a valid value.
            let mut al: libc::attrlist = unsafe { std::mem::zeroed() };
            al.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
            al.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID;
            let mut buf = Buf {
                length: 0,
                uuid: [0; 16],
            };
            // SAFETY: `c` is NUL-terminated; `al` and `buf` are owned, writable and sized as
            // passed; all outlive the call.
            let r = unsafe {
                libc::getattrlist(
                    c.as_ptr(),
                    (&raw mut al).cast(),
                    (&raw mut buf).cast(),
                    std::mem::size_of::<Buf>(),
                    0,
                )
            };
            (r == 0 && buf.length as usize >= std::mem::size_of::<Buf>()).then_some(buf.uuid)
        }

        pub(crate) fn from_uuid(u: &[u8; 16]) -> u64 {
            let (a, b) = u.split_at(8);
            let a = u64::from_be_bytes(a.try_into().unwrap_or_default());
            let b = u64::from_be_bytes(b.try_into().unwrap_or_default());
            (a ^ b) | MAC_VOLUME_ID_BIT
        }

        /// FNV-1a: stable across Rust versions and runs (unlike `DefaultHasher`).
        fn fnv1a(b: &[u8]) -> u64 {
            b.iter().fold(0xcbf2_9ce4_8422_2325, |h, x| {
                (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3)
            })
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn drive_type(_root: &Path) -> Option<u32> {
        None
    }

    /// The mount that holds `root` (longest mount point that is a path prefix), from the kernel's
    /// cached mount table (`getfsstat` with `MNT_NOWAIT`, which never asks a file server, so a
    /// dead SMB share can't hang this): not `MNT_LOCAL` → remote, `MNT_REMOVABLE` → removable,
    /// else fixed. `None` if the table can't be read.
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    pub fn drive_type(root: &Path) -> Option<u32> {
        use super::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};
        // <sys/mount.h>; the libc crate does not export MNT_REMOVABLE for Apple targets.
        const MNT_REMOVABLE: u32 = 0x0000_0200;
        // SAFETY: a null buffer with size 0 asks only for the number of mounts.
        let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let n = usize::try_from(n).ok().filter(|n| *n > 0)?;
        // Room for mounts added between the two calls.
        let cap = n + 8;
        // SAFETY: an all-zero statfs is a valid value; the vector owns `cap` of them.
        let mut buf: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; cap];
        let bytes = libc::c_int::try_from(cap * std::mem::size_of::<libc::statfs>()).ok()?;
        // SAFETY: `buf` is writable for `bytes` bytes and outlives the call.
        let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        let got = usize::try_from(got).ok()?.min(cap);
        let text = |b: &[libc::c_char]| {
            let bytes: Vec<u8> = b
                .iter()
                .map(|c| c.to_ne_bytes()[0])
                .take_while(|c| *c != 0)
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let best = buf[..got]
            .iter()
            .filter(|m| root.starts_with(Path::new(&text(&m.f_mntonname))))
            .max_by_key(|m| text(&m.f_mntonname).len())?;
        let flags = best.f_flags;
        Some(if flags & (libc::MNT_LOCAL as u32) == 0 {
            DRIVE_REMOTE
        } else if flags & MNT_REMOVABLE != 0 {
            DRIVE_REMOVABLE
        } else {
            DRIVE_FIXED
        })
    }
}

/// Where a folder root lives, as far as the watcher is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    /// Fixed disk, RAM disk, optical.
    Local,
    /// USB stick, SD card: watched; the root probe notices when it goes away.
    Removable,
    /// UNC share or a mapped network drive letter: reconcile-only.
    Network,
    /// Could not tell (treated like local).
    Unknown,
}

// `DRIVE_*` live in windows-sys' `Win32_System_WindowsProgramming` feature, which the workspace
// doesn't enable; the values are fixed by the Win32 ABI.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// Whether a path is a UNC network path (`\\server\share`, `\\?\UNC\…`).
pub fn is_unc(root: &Path) -> bool {
    let s = root.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    lower.starts_with(r"\\?\unc\")
        || (s.starts_with(r"\\") && !s.starts_with(r"\\?\") && !s.starts_with(r"\\.\"))
}

/// Classifies the drive a root lives on: UNC prefix, else `GetDriveTypeW` on its drive letter
/// (which also recognises mapped network drives).
pub fn drive_kind(root: &Path) -> DriveKind {
    if is_unc(root) {
        return DriveKind::Network;
    }
    match imp::drive_type(root) {
        Some(DRIVE_REMOTE) => DriveKind::Network,
        Some(DRIVE_REMOVABLE) => DriveKind::Removable,
        Some(DRIVE_FIXED | DRIVE_CDROM | DRIVE_RAMDISK) => DriveKind::Local,
        _ => DriveKind::Unknown,
    }
}

/// Identity of `path` (file or directory). Follows a final symlink (the walker only asks for
/// entries it decided to follow).
pub fn identity(path: &Path) -> io::Result<FileIdentity> {
    imp::identity(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_stable_across_rename_and_differs_between_files() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.txt");
        let b = d.path().join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let ia = identity(&a).unwrap();
        let ib = identity(&b).unwrap();
        assert_ne!(ia.file_id, ib.file_id);
        assert_eq!(ia.volume_serial, ib.volume_serial);
        let moved = d.path().join("moved.txt");
        std::fs::rename(&a, &moved).unwrap();
        assert_eq!(identity(&moved).unwrap(), ia);
        assert!(identity(d.path()).is_ok(), "directories (roots) too");
        let md = std::fs::metadata(&b).unwrap();
        assert!(!is_online_only(&md));
    }

    #[test]
    fn drive_kinds() {
        assert_eq!(
            drive_kind(Path::new(r"\\server\share\x")),
            DriveKind::Network
        );
        assert_eq!(
            drive_kind(Path::new(r"\\?\UNC\server\share")),
            DriveKind::Network
        );
        assert!(!is_unc(Path::new(r"\\?\C:\x")));
        assert!(!is_unc(Path::new(r"\\.\pipe\x")));
        let d = tempfile::tempdir().unwrap();
        if cfg!(windows) {
            assert!(
                matches!(drive_kind(d.path()), DriveKind::Local),
                "temp dir is on a fixed disk: {:?}",
                drive_kind(d.path())
            );
            assert_eq!(drive_kind(Path::new("relative")), DriveKind::Unknown);
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn mac_local_volume_and_regular_files_are_not_online_only() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        assert_eq!(drive_kind(&root), DriveKind::Local);
        assert_eq!(drive_kind(Path::new("/")), DriveKind::Local);
        let f = root.join("a.txt");
        std::fs::write(&f, "a").unwrap();
        assert!(!is_online_only(&std::fs::symlink_metadata(&f).unwrap()));
    }

    /// `st_dev` changed across a restart on a user's Mac, and every folder looked moved; the
    /// volume id is the volume UUID, so it is the same for every file of the volume and is never
    /// a `dev_t`.
    #[test]
    #[cfg(target_os = "macos")]
    fn mac_volume_id_is_the_volume_uuid_not_st_dev() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let f = root.join("a.txt");
        std::fs::write(&f, "a").unwrap();
        let id = identity(&f).unwrap().volume_serial;
        assert_ne!(id & MAC_VOLUME_ID_BIT, 0, "{id:#x} is not a volume id");
        assert_ne!(id, std::fs::metadata(&f).unwrap().dev());
        assert_eq!(
            identity(&root).unwrap().volume_serial,
            id,
            "same volume, same id"
        );
        // The temp dir is on the Data volume; its mount point answers with the same UUID.
        let data = Path::new("/System/Volumes/Data");
        if data.exists()
            && std::fs::metadata(data).unwrap().dev() == std::fs::metadata(&f).unwrap().dev()
        {
            assert_eq!(identity(data).unwrap().volume_serial, id);
        }
        let u = [0xAB; 16];
        assert_eq!(
            imp::mac_volume::from_uuid(&u),
            MAC_VOLUME_ID_BIT,
            "halves XOR to 0"
        );
    }
}
