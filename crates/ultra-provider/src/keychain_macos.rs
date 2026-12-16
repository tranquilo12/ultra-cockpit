//! Direct `Security.framework` read of one generic password. It never opens a dialog.
//!
//! `build.rs` links the two frameworks.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use crate::auth::{AuthError, KeychainReader};
use crate::secret::SecretToken;

type CfRef = *const c_void;
type CfIndex = isize;
type CfTypeId = usize;
type OsStatus = i32;

const UTF8: u32 = 0x0800_0100;
const ERR_SEC_SUCCESS: OsStatus = 0;
const ERR_SEC_ITEM_NOT_FOUND: OsStatus = -25_300;
const ERR_SEC_INTERACTION_NOT_ALLOWED: OsStatus = -25_308;

/// Only the address of a callback table is used.
#[repr(C)]
struct CallbackTable {
    _private: [u8; 0],
}

unsafe extern "C" {
    static kCFBooleanTrue: CfRef;
    static kCFTypeDictionaryKeyCallBacks: CallbackTable;
    static kCFTypeDictionaryValueCallBacks: CallbackTable;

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
    fn CFGetTypeID(object: CfRef) -> CfTypeId;
    fn CFDataGetTypeID() -> CfTypeId;
    fn CFDataGetLength(data: CfRef) -> CfIndex;
    fn CFDataGetBytePtr(data: CfRef) -> *const u8;
    fn CFRelease(object: CfRef);
}

unsafe extern "C" {
    static kSecClass: CfRef;
    static kSecClassGenericPassword: CfRef;
    static kSecAttrService: CfRef;
    static kSecAttrAccount: CfRef;
    static kSecReturnData: CfRef;
    static kSecMatchLimit: CfRef;
    static kSecMatchLimitOne: CfRef;

    fn SecItemCopyMatching(query: CfRef, result: *mut CfRef) -> OsStatus;
    fn SecKeychainSetUserInteractionAllowed(allowed: u8) -> OsStatus;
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

fn cf_string(text: &str) -> Result<Owned, AuthError> {
    let length = CfIndex::try_from(text.len())
        .map_err(|_| AuthError::MalformedCredentials("Keychain item name"))?;
    // SAFETY: the pointer and length describe `text`, and Core Foundation copies the bytes.
    let string = unsafe {
        Owned::new(CFStringCreateWithBytes(
            ptr::null(),
            text.as_ptr(),
            length,
            UTF8,
            0,
        ))
    };
    string.ok_or(AuthError::MalformedCredentials("Keychain item name"))
}

fn status_result(status: OsStatus) -> Result<(), AuthError> {
    match status {
        ERR_SEC_SUCCESS => Ok(()),
        ERR_SEC_ITEM_NOT_FOUND => Err(AuthError::CredentialsMissing),
        ERR_SEC_INTERACTION_NOT_ALLOWED => Err(AuthError::KeychainInteractionNotAllowed),
        status => Err(AuthError::KeychainFailed { status }),
    }
}

/// The macOS login Keychain.
#[derive(Debug, Clone, Copy, Default)]
pub struct MacOsKeychainReader;

impl KeychainReader for MacOsKeychainReader {
    fn read_generic_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretToken, AuthError> {
        // This setting is for the whole process and stays off. A locked or restricted item
        // must give an error, not a dialog that no one can answer.
        // SAFETY: the call takes one Boolean by value.
        let status = unsafe { SecKeychainSetUserInteractionAllowed(0) };
        if status != ERR_SEC_SUCCESS {
            return Err(AuthError::KeychainFailed { status });
        }

        let service = cf_string(service)?;
        let account = cf_string(account)?;
        // SAFETY: these are immutable constants that the frameworks initialize at load.
        let (keys, values) = unsafe {
            (
                [
                    kSecClass,
                    kSecAttrService,
                    kSecAttrAccount,
                    kSecReturnData,
                    kSecMatchLimit,
                ],
                [
                    kSecClassGenericPassword,
                    service.get(),
                    account.get(),
                    kCFBooleanTrue,
                    kSecMatchLimitOne,
                ],
            )
        };
        // SAFETY: both arrays hold `keys.len()` valid CF objects. The callback tables are the
        // standard ones, so the dictionary retains every entry.
        let query = unsafe {
            Owned::new(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as CfIndex,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))
        }
        .ok_or(AuthError::KeychainFailed { status: -1 })?;

        let mut result: CfRef = ptr::null();
        // SAFETY: `query` is a valid dictionary and `result` is a valid output slot.
        let status = unsafe { SecItemCopyMatching(query.get(), &mut result) };
        // SAFETY: `SecItemCopyMatching` passes ownership of a non-null result to the caller.
        let result = unsafe { Owned::new(result) };
        status_result(status)?;
        let data = result.ok_or(AuthError::CredentialsMissing)?;
        // SAFETY: `data` is a live CF object, and its type is checked before the data calls.
        let bytes = unsafe {
            if CFGetTypeID(data.get()) != CFDataGetTypeID() {
                return Err(AuthError::MalformedCredentials("Keychain item type"));
            }
            let length = usize::try_from(CFDataGetLength(data.get())).unwrap_or(0);
            let start = CFDataGetBytePtr(data.get());
            if length == 0 || start.is_null() {
                return Err(AuthError::CredentialsMissing);
            }
            // The slice is copied before `data` is released.
            std::slice::from_raw_parts(start, length).to_vec()
        };
        String::from_utf8(bytes)
            .map(SecretToken::new)
            .map_err(|_| AuthError::MalformedCredentials("Keychain item is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_status_keeps_its_meaning() {
        assert_eq!(status_result(0), Ok(()));
        assert_eq!(status_result(-25_300), Err(AuthError::CredentialsMissing));
        assert_eq!(
            status_result(-25_308),
            Err(AuthError::KeychainInteractionNotAllowed)
        );
        assert_eq!(
            status_result(-25_293),
            Err(AuthError::KeychainFailed { status: -25_293 })
        );
    }
}
