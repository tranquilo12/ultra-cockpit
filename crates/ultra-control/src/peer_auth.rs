//! Code-signature check of the process at the other end of a private Unix-domain socket.
//!
//! The kernel gives the audit token of the peer (`LOCAL_PEERTOKEN`). `Security.framework` finds
//! the running code of that token and checks it against a requirement that pins the team and the
//! identifier.
//!
//! Limit: the kernel reads the token from the process that holds the peer PID at the time of the
//! call. `exec` keeps the PID and the socket. Thus a hostile process of the same user can send
//! bytes and then become a signed program. This check refuses unsigned clients and scripts that
//! speak to the socket. It cannot stop hostile code that already runs as the same user. A
//! transport that attaches a token to each message, such as XPC, is necessary for that.

use std::io;
use std::os::fd::AsRawFd;

/// The only team that signs Ultra Cockpit clients (the `OU` of the leaf certificate).
pub const TEAM_ID: &str = "G79P94VFF2";
pub const MENUBAR_IDENTIFIER: &str = "local.ultra-cockpit.menubar";
pub const CLI_IDENTIFIER: &str = "local.ultra-cockpit.cli";

const MENUBAR_REQUIREMENT: &str = "anchor apple generic and \
    certificate leaf[subject.OU] = \"G79P94VFF2\" and identifier \"local.ultra-cockpit.menubar\"";
const CLI_REQUIREMENT: &str = "anchor apple generic and \
    certificate leaf[subject.OU] = \"G79P94VFF2\" and identifier \"local.ultra-cockpit.cli\"";

/// The audit token of a peer (`audit_token_t`). It holds the PID and the PID version, so `exec`
/// changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditToken([u32; 8]);

impl AuditToken {
    /// Read the token of the peer of a connected Unix-domain stream socket.
    pub fn of_peer(socket: &impl AsRawFd) -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        {
            macos::peer_token(socket.as_raw_fd()).map(Self)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = socket;
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

/// An allowlisted client with a valid signature of [`TEAM_ID`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedPeer {
    /// The menu bar app. Only this client can show the person an approval request.
    Menubar,
    Cli,
}

#[derive(Debug, thiserror::Error)]
pub enum PeerAuthError {
    #[error("{call} failed with status {status}")]
    Security { call: &'static str, status: i32 },
    /// Unsigned code, another team or identifier, an expired certificate, or changed code.
    #[error("the peer does not meet the signing requirement (status {status})")]
    Rejected { status: i32 },
    #[error("peer code signing is available on macOS only")]
    Unsupported,
}

/// Decides which signed client, if any, holds a connection.
pub trait PeerVerifier: Send + Sync {
    /// `Ok` means a valid signature of [`TEAM_ID`] with the identifier that the value names.
    /// The call can take some milliseconds, so do not run it on an async worker thread.
    fn identify(&self, token: &AuditToken) -> Result<SignedPeer, PeerAuthError>;
}

/// The verifier of each production daemon.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacOsPeerVerifier;

impl PeerVerifier for MacOsPeerVerifier {
    fn identify(&self, token: &AuditToken) -> Result<SignedPeer, PeerAuthError> {
        match check_requirement(token, MENUBAR_REQUIREMENT) {
            Ok(()) => Ok(SignedPeer::Menubar),
            Err(PeerAuthError::Rejected { .. }) => {
                check_requirement(token, CLI_REQUIREMENT).map(|()| SignedPeer::Cli)
            }
            Err(error) => Err(error),
        }
    }
}

/// Check the running code of `token` against one code requirement.
///
/// [`MacOsPeerVerifier`] passes only the pinned requirements. The function is public so that a
/// test can prove the success path with a program that Apple signed.
pub fn check_requirement(token: &AuditToken, requirement: &str) -> Result<(), PeerAuthError> {
    #[cfg(target_os = "macos")]
    {
        macos::check(&token.0, requirement)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (token, requirement);
        Err(PeerAuthError::Unsupported)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::io;
    use std::os::fd::RawFd;
    use std::ptr::{self, NonNull};

    use super::PeerAuthError;

    type CfRef = *const c_void;
    type CfIndex = isize;
    type OsStatus = i32;

    const SOL_LOCAL: libc::c_int = 0;
    const LOCAL_PEERTOKEN: libc::c_int = 0x006;
    const UTF8: u32 = 0x0800_0100;
    const DEFAULT_FLAGS: u32 = 0;
    /// `kSecCSConsiderExpiration`: a signature of an expired certificate is not valid.
    const CONSIDER_EXPIRATION: u32 = 1 << 31;
    const ERR_SEC_SUCCESS: OsStatus = 0;
    const ERR_SEC_ALLOCATE: OsStatus = -108;

    /// Only the address of a callback table is used.
    #[repr(C)]
    struct CallbackTable {
        _private: [u8; 0],
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: CallbackTable;
        static kCFTypeDictionaryValueCallBacks: CallbackTable;

        fn CFDataCreate(allocator: CfRef, bytes: *const u8, length: CfIndex) -> CfRef;
        fn CFStringCreateWithBytes(
            allocator: CfRef,
            bytes: *const u8,
            length: CfIndex,
            encoding: u32,
            is_external: u8,
        ) -> CfRef;
        fn CFDictionaryCreate(
            allocator: CfRef,
            keys: *const CfRef,
            values: *const CfRef,
            count: CfIndex,
            key_callbacks: *const CallbackTable,
            value_callbacks: *const CallbackTable,
        ) -> CfRef;
        fn CFRelease(object: CfRef);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecGuestAttributeAudit: CfRef;

        fn SecCodeCopyGuestWithAttributes(
            host: CfRef,
            attributes: CfRef,
            flags: u32,
            guest: *mut CfRef,
        ) -> OsStatus;
        fn SecRequirementCreateWithString(
            text: CfRef,
            flags: u32,
            requirement: *mut CfRef,
        ) -> OsStatus;
        fn SecCodeCheckValidityWithErrors(
            code: CfRef,
            flags: u32,
            requirement: CfRef,
            errors: *mut CfRef,
        ) -> OsStatus;
    }

    /// One Core Foundation object that this code owns under the Create rule.
    struct Owned(NonNull<c_void>);

    impl Owned {
        /// # Safety
        /// `object` must be null or an object whose ownership passes to the caller.
        unsafe fn new(object: CfRef) -> Option<Self> {
            NonNull::new(object.cast_mut()).map(Self)
        }

        fn get(&self) -> CfRef {
            self.0.as_ptr()
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `new` took one ownership of a non-null object, and this releases it once.
            unsafe { CFRelease(self.get()) }
        }
    }

    fn allocated(object: Option<Owned>, call: &'static str) -> Result<Owned, PeerAuthError> {
        object.ok_or(PeerAuthError::Security {
            call,
            status: ERR_SEC_ALLOCATE,
        })
    }

    pub(super) fn peer_token(fd: RawFd) -> io::Result<[u32; 8]> {
        let mut token = [0u32; 8];
        let expected = size_of_val(&token) as libc::socklen_t;
        let mut length = expected;
        // SAFETY: `token` is writable for `length` bytes, and the kernel writes no more. A file
        // descriptor that is not a connected local socket only gives an error.
        let result = unsafe {
            libc::getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        if length != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the peer audit token has an unexpected size",
            ));
        }
        Ok(token)
    }

    /// The requirement object. It is never null: a null requirement accepts every signed program.
    fn requirement_from_text(text: &str) -> Result<Owned, PeerAuthError> {
        // SAFETY: the pointer and length describe `text`, and Core Foundation copies the bytes.
        let string = unsafe {
            Owned::new(CFStringCreateWithBytes(
                ptr::null(),
                text.as_ptr(),
                text.len() as CfIndex,
                UTF8,
                0,
            ))
        };
        let string = allocated(string, "CFStringCreateWithBytes")?;
        let mut requirement: CfRef = ptr::null();
        // SAFETY: `string` is live, and `requirement` is a valid out-pointer.
        let status = unsafe {
            SecRequirementCreateWithString(string.get(), DEFAULT_FLAGS, &mut requirement)
        };
        // SAFETY: a non-null result is returned under the Create rule.
        match unsafe { Owned::new(requirement) } {
            Some(requirement) if status == ERR_SEC_SUCCESS => Ok(requirement),
            _ => Err(PeerAuthError::Security {
                call: "SecRequirementCreateWithString",
                status,
            }),
        }
    }

    /// The running code that the audit token names.
    fn guest_code(token: &[u32; 8]) -> Result<Owned, PeerAuthError> {
        let mut bytes = [0u8; 32];
        for (chunk, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(token) {
            *chunk = word.to_ne_bytes();
        }
        // SAFETY: the pointer and length describe `bytes`, and Core Foundation copies them.
        let data = unsafe {
            Owned::new(CFDataCreate(
                ptr::null(),
                bytes.as_ptr(),
                bytes.len() as CfIndex,
            ))
        };
        let data = allocated(data, "CFDataCreate")?;
        // SAFETY: this is an immutable constant that the framework initializes at load.
        let keys = [unsafe { kSecGuestAttributeAudit }];
        let values = [data.get()];
        // SAFETY: both arrays hold one live Core Foundation object, and the dictionary retains
        // them through the type callbacks.
        let attributes = unsafe {
            Owned::new(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))
        };
        let attributes = allocated(attributes, "CFDictionaryCreate")?;
        let mut guest: CfRef = ptr::null();
        // SAFETY: a null host is the system root of code, `attributes` is live, and `guest` is a
        // valid out-pointer.
        let status = unsafe {
            SecCodeCopyGuestWithAttributes(ptr::null(), attributes.get(), DEFAULT_FLAGS, &mut guest)
        };
        // SAFETY: a non-null result is returned under the Create rule.
        match unsafe { Owned::new(guest) } {
            Some(guest) if status == ERR_SEC_SUCCESS => Ok(guest),
            _ => Err(PeerAuthError::Security {
                call: "SecCodeCopyGuestWithAttributes",
                status,
            }),
        }
    }

    pub(super) fn check(token: &[u32; 8], requirement: &str) -> Result<(), PeerAuthError> {
        let requirement = requirement_from_text(requirement)?;
        let code = guest_code(token)?;
        let mut errors: CfRef = ptr::null();
        // SAFETY: both objects are live, and `errors` is a valid out-pointer.
        let status = unsafe {
            SecCodeCheckValidityWithErrors(
                code.get(),
                CONSIDER_EXPIRATION,
                requirement.get(),
                &mut errors,
            )
        };
        // SAFETY: a non-null error object is returned under the Create rule.
        let _errors = unsafe { Owned::new(errors) };
        if status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(PeerAuthError::Rejected { status })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CLI_IDENTIFIER, CLI_REQUIREMENT, MENUBAR_IDENTIFIER, MENUBAR_REQUIREMENT, TEAM_ID,
    };

    #[test]
    fn each_requirement_pins_the_apple_anchor_the_team_and_one_identifier() {
        for (requirement, identifier) in [
            (MENUBAR_REQUIREMENT, MENUBAR_IDENTIFIER),
            (CLI_REQUIREMENT, CLI_IDENTIFIER),
        ] {
            assert_eq!(
                requirement,
                format!(
                    "anchor apple generic and certificate leaf[subject.OU] = \"{TEAM_ID}\" \
                     and identifier \"{identifier}\""
                )
            );
        }
    }
}
