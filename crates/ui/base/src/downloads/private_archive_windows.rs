//! Windows archive staging with a protected, owner-only DACL at creation.
//! The final archive stays private, like Unix mode 0600. This protects against
//! inherited read access, not same-user processes, privileged backup/admin
//! access, or an adversary who can replace names in the destination directory.
//! A network drive or a volume without access rights, such as a FAT stick, gets an ordinary file.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};

use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetSecurityDescriptorControl, GetTokenInformation, IsValidAcl, IsValidSid,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetVolumeInformationByHandleW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR};

struct LocalMemory(*mut c_void);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this pointer comes from a Win32 LocalAlloc-returning API.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

fn invalid() -> io::Error {
    io::Error::other("private archive permissions unavailable")
}

fn win_error(error: windows::core::Error) -> io::Error {
    let code = error.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        // Includes ERROR_FILE_EXISTS and ERROR_ALREADY_EXISTS, which tempfile retries.
        io::Error::from_raw_os_error((code & 0xffff) as i32)
    } else {
        invalid()
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

/// TOKEN_USER's SID pointer is valid only while this aligned buffer lives.
struct UserSid(Vec<usize>);

impl UserSid {
    fn current() -> io::Result<Self> {
        let mut token = HANDLE::default();
        // SAFETY: a valid process pseudo-handle and writable token out-parameter.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(win_error)?;
        // SAFETY: OpenProcessToken returned an owned real handle.
        let _owned = unsafe { OwnedHandle::from_raw_handle(token.0) };
        let mut len = 0u32;
        // SAFETY: null buffer requests the required length only.
        unsafe {
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        }
        if len < size_of::<TOKEN_USER>() as u32 || len > 64 * 1024 {
            return Err(invalid());
        }
        let capacity = len;
        let mut data = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        // SAFETY: aligned, writable, capacity-byte buffer.
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(data.as_mut_ptr().cast()),
                capacity,
                &mut len,
            )
        }
        .map_err(win_error)?;
        if len < size_of::<TOKEN_USER>() as u32 || len > capacity {
            return Err(invalid());
        }
        let start = data.as_ptr() as usize;
        let end = start.checked_add(len as usize).ok_or_else(invalid)?;
        // SAFETY: successful TokenUser query filled a suitably aligned TOKEN_USER.
        let sid = unsafe { (*data.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let addr = sid.0 as usize;
        if addr < start || addr.checked_add(8).is_none_or(|last| last > end) {
            return Err(invalid());
        }
        // SID header is 8 bytes; byte 1 is SubAuthorityCount.
        // SAFETY: the complete header was checked within the returned buffer.
        let count = unsafe { *sid.0.cast::<u8>().add(1) } as usize;
        if count > 15
            || addr
                .checked_add(8 + 4 * count)
                .is_none_or(|last| last > end)
            // SAFETY: the complete SID fits in the returned buffer.
            || !unsafe { IsValidSid(sid) }.as_bool()
        {
            return Err(invalid());
        }
        Ok(Self(data))
    }

    fn sid(&self) -> PSID {
        // SAFETY: checked on construction; the buffer is never resized.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn string(&self) -> io::Result<String> {
        let mut out = PWSTR::null();
        // SAFETY: validated SID and writable out-pointer.
        unsafe { ConvertSidToStringSidW(self.sid(), &mut out) }.map_err(win_error)?;
        let _owner = LocalMemory(out.0.cast());
        if out.0.is_null() {
            return Err(invalid());
        }
        // SAFETY: Win32 returned a NUL-terminated SID string owned until _owner drops.
        unsafe { out.to_string() }.map_err(|_| invalid())
    }
}

struct Descriptor(LocalMemory);

impl Descriptor {
    fn new(sddl: &str) -> io::Result<Self> {
        let wide = wide(OsStr::new(sddl));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: NUL-terminated string and writable descriptor out-pointer.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                1,
                &mut descriptor,
                None,
            )
        }
        .map_err(win_error)?;
        if descriptor.0.is_null() {
            return Err(invalid());
        }
        Ok(Self(LocalMemory(descriptor.0)))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

/// Canonicalized local DOS drive paths only, no UNC or mapped network drive.
fn is_local_drive(directory: &Path) -> bool {
    let drive = match directory.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => letter,
            _ => return false,
        },
        _ => return false,
    };
    if !directory.is_absolute() {
        return false;
    }
    let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
    // DRIVE_REMOVABLE=2, DRIVE_FIXED=3; the actual file volume is checked below.
    // SAFETY: NUL-terminated root path.
    matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3)
}

fn volume_keeps_acls(file: &File) -> io::Result<bool> {
    const FILE_PERSISTENT_ACLS: u32 = 0x8;
    let handle = HANDLE(file.as_raw_handle());
    let mut flags = 0;
    // SAFETY: live file handle and writable output.
    unsafe { GetVolumeInformationByHandleW(handle, None, None, None, Some(&mut flags), None) }
        .map_err(win_error)?;
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

fn verify(file: &File, user: &UserSid) -> io::Result<()> {
    let handle = HANDLE(file.as_raw_handle());
    let mut owner = PSID::default();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: live handle and writable outputs. Win32 allocates the descriptor.
    unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    }
    .ok()
    .map_err(win_error)?;
    let _descriptor = LocalMemory(descriptor.0);
    if descriptor.0.is_null() || dacl.is_null() || owner.0.is_null() {
        return Err(invalid());
    }

    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor remains alive through _descriptor.
    unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) }
        .map_err(win_error)?;

    // SE_DACL_PROTECTED=0x1000. Require exactly one valid, explicit allow ACE.
    // SAFETY: pointers into the returned security descriptor remain valid.
    if control & 0x1000 == 0
        || !unsafe { IsValidAcl(dacl) }.as_bool()
        || unsafe { (*dacl).AceCount } != 1
        || !unsafe { IsValidSid(owner) }.as_bool()
        || unsafe { EqualSid(owner, user.sid()) }.is_err()
    {
        return Err(invalid());
    }

    let mut ptr = std::ptr::null_mut();
    // SAFETY: validated ACL with exactly one ACE and writable out-pointer.
    unsafe { GetAce(dacl, 0, &mut ptr) }.map_err(win_error)?;
    if ptr.is_null() {
        return Err(invalid());
    }
    // SAFETY: GetAce returned a pointer within the validated ACL.
    let header = unsafe { &*ptr.cast::<ACE_HEADER>() };
    let sid_offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
    let ace_size = header.AceSize as usize;
    if header.AceType != 0 || header.AceFlags != 0 || ace_size < sid_offset + 8 {
        return Err(invalid());
    }
    // SAFETY: ACE size includes the complete SID header.
    let sid_ptr = unsafe { ptr.cast::<u8>().add(sid_offset) };
    let count = unsafe { *sid_ptr.add(1) } as usize;
    if count > 15 || sid_offset + 8 + 4 * count != ace_size {
        return Err(invalid());
    }
    let sid = PSID(sid_ptr.cast());
    // SAFETY: validated ACE type and size; SID fully fits in AceSize.
    let ace = unsafe { &*ptr.cast::<ACCESS_ALLOWED_ACE>() };
    if ace.Mask != FILE_ALL_ACCESS.0
        || !unsafe { IsValidSid(sid) }.as_bool()
        || unsafe { EqualSid(sid, user.sid()) }.is_err()
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn check(file: &File) -> io::Result<()> {
    verify(file, &UserSid::current()?)
}

/// `None` where a file cannot have access rights of its own.
pub(super) fn create(
    builder: &tempfile::Builder,
    directory: &Path,
) -> io::Result<Option<tempfile::NamedTempFile>> {
    if !is_local_drive(directory) {
        return Ok(None);
    }
    let user = UserSid::current()?;
    let sid = user.string()?;
    let descriptor = Descriptor::new(&format!("O:{sid}D:P(A;;FA;;;{sid})"))?;
    let attributes = descriptor.attributes();
    let named = builder.make_in(directory, |path| {
        let name = wide(path.as_os_str());
        // SAFETY: path and security descriptor live through CreateFileW.
        // CREATE_NEW never opens an existing file.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                Some(&attributes),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(win_error)?;
        // SAFETY: owned file handle from successful CreateFileW.
        Ok(unsafe { File::from_raw_handle(handle.0) })
    })?;
    // NamedTempFile now owns cleanup, and no payload was written.
    if !volume_keeps_acls(named.as_file())? {
        return Ok(None);
    }
    verify(named.as_file(), &user)?;
    Ok(Some(named))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::{BulkDestination, PartFile};
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;

    #[test]
    fn archive_private_in_shared_parent_before_and_after_no_clobber() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("shared");
        let sid = UserSid::current().unwrap().string().unwrap();
        // Current user full control; Everyone has inheritable read.
        // Ordinary staging is the positive control for inheritance.
        let desc =
            Descriptor::new(&format!("O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;GR;;;WD)")).unwrap();
        let parent_name = wide(parent.as_os_str());
        unsafe { CreateDirectoryW(PCWSTR(parent_name.as_ptr()), Some(&desc.attributes())) }
            .unwrap();
        let target = parent.join("Archive.zip");
        let destination = BulkDestination::confirm(&parent).unwrap();
        let ordinary = PartFile::create_at(&parent.join("ordinary.txt"), None).unwrap();
        assert!(
            check(ordinary.file.as_file()).is_err(),
            "ordinary staging should inherit broad ACL"
        );
        drop(ordinary);

        let mut archive = PartFile::create_private_archive(&target, destination.clone()).unwrap();
        check(archive.file.as_file()).unwrap();
        archive.write(b"synthetic payload").unwrap();
        let part_path = archive.file.path().to_owned();
        std::fs::write(&target, b"competitor").unwrap();
        let saved = archive.finish_bulk_from(None).unwrap();
        assert_ne!(saved, target);
        assert_eq!(std::fs::read(&target).unwrap(), b"competitor");
        assert_eq!(std::fs::read(&saved).unwrap(), b"synthetic payload");
        check(&File::open(&saved).unwrap()).unwrap();
        assert!(!part_path.exists());

        let mut abandoned =
            PartFile::create_private_archive(&parent.join("Abandoned.zip"), destination).unwrap();
        let abandoned_path = abandoned.file.path().to_owned();
        abandoned.write(b"synthetic private data").unwrap();
        check(&File::open(&abandoned_path).unwrap()).unwrap();
        drop(abandoned);
        assert!(!abandoned_path.exists());
        assert!(!parent.join("Abandoned.zip").exists());
    }

    #[test]
    fn an_archive_on_a_network_drive_is_an_ordinary_file() {
        let builder = tempfile::Builder::new();
        for share in [r"\\server\share\folder", r"\\?\UNC\server\share\folder"] {
            assert!(create(&builder, Path::new(share)).unwrap().is_none());
        }
    }
}
