//! API credentials use an operating-system vault. Settings contain only the entry ID.

use std::io;

#[cfg(target_os = "linux")]
pub(crate) use platform::check_unlocked;

#[cfg(any(windows, target_os = "macos"))]
const SERVICE: &str = "org.sonafolio.preview.inference";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interaction {
    Background,
    UserInitiated,
}

impl Interaction {
    fn perform<T>(self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        #[cfg(target_os = "macos")]
        {
            platform::with_interaction(self, action)
        }
        #[cfg(not(target_os = "macos"))]
        action()
    }

    pub(crate) fn save(self, id: &str, secret: &str) -> io::Result<()> {
        self.perform(|| platform::save(id, secret.as_bytes()))
    }

    pub(crate) fn load(self, id: &str) -> io::Result<Option<String>> {
        self.perform(|| platform::load(id))?
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|_| io::Error::other("The password saved for this server is invalid."))
            })
            .transpose()
    }
}

pub(super) fn save(id: &str, secret: &str) -> io::Result<()> {
    Interaction::UserInitiated.save(id, secret)
}

pub(super) fn remove(id: &str) -> io::Result<()> {
    Interaction::UserInitiated.perform(|| platform::remove(id))
}

pub(crate) fn needs_interaction(error: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    return error
        .get_ref()
        .is_some_and(|e| e.is::<platform::KeychainUnavailable>());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = error;
        false
    }
}

#[cfg(windows)]
mod platform {
    use super::{SERVICE, io};
    use std::{ffi::c_void, ptr, slice};
    use windows_sys::Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::{
            CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
            CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
        },
    };

    pub fn save(id: &str, secret: &[u8]) -> io::Result<()> {
        if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "API key is too long.",
            ));
        }
        let mut target = target(id);
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..CREDENTIALW::default()
        };
        // The target and blob stay allocated while CredWriteW copies the input credential.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn load(id: &str) -> io::Result<Option<Vec<u8>>> {
        let target = target(id);
        let mut credential = ptr::null_mut();
        // CredReadW returns an allocation owned by Credential Manager on success.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
            let error = io::Error::last_os_error();
            return if missing(&error) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let allocation = Credential(credential);
        // CredReadW guarantees the returned pointer and any non-empty blob until CredFree.
        let entry = unsafe { &*allocation.0 };
        let bytes = if entry.CredentialBlobSize == 0 {
            Vec::new()
        } else {
            unsafe {
                slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize)
            }
            .to_vec()
        };
        Ok(Some(bytes))
    }

    pub fn remove(id: &str) -> io::Result<()> {
        let target = target(id);
        // The target points to a null-terminated UTF-16 string for the duration of the call.
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let error = io::Error::last_os_error();
            if !missing(&error) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn target(id: &str) -> Vec<u16> {
        format!("{SERVICE}/{id}")
            .encode_utf16()
            .chain([0])
            .collect()
    }

    fn missing(error: &io::Error) -> bool {
        error.raw_os_error() == Some(ERROR_NOT_FOUND as i32)
    }

    struct Credential(*mut CREDENTIALW);

    impl Drop for Credential {
        fn drop(&mut self) {
            // This pointer is the sole allocation from a successful CredReadW call.
            unsafe { CredFree(self.0.cast::<c_void>()) }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{SERVICE, io};
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password, generic_password, set_generic_password,
    };

    use super::Interaction;
    use security_framework::os::macos::keychain::SecKeychain;

    #[derive(Debug)]
    pub(super) struct KeychainUnavailable;
    impl std::fmt::Display for KeychainUnavailable {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Keychain access requires your approval.")
        }
    }
    impl std::error::Error for KeychainUnavailable {}

    fn blocked() -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, KeychainUnavailable)
    }

    // Security.framework's UI switch is process-wide. Serialize individual
    // vault calls, never network requests, and preserve an existing UI ban.
    pub(super) fn with_interaction<T>(
        mode: Interaction,
        action: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _access = GATE.lock().map_err(|_| blocked())?;
        let _silent = if mode == Interaction::Background
            && SecKeychain::user_interaction_allowed().map_err(|_| blocked())?
        {
            Some(SecKeychain::disable_user_interaction().map_err(|_| blocked())?)
        } else {
            None
        };
        action().map_err(|error| {
            if error
                .get_ref()
                .and_then(|e| e.downcast_ref::<security_framework::base::Error>())
                .is_some_and(|e| matches!(e.code(), -25308 | -25293 | -128 | -25315))
            {
                blocked()
            } else {
                error
            }
        })
    }

    #[cfg(test)]
    #[test]
    fn background_calls_suppress_keychain_ui_and_restore_it_on_error() {
        let before = SecKeychain::user_interaction_allowed().unwrap();
        let err = with_interaction(Interaction::Background, || {
            assert!(!SecKeychain::user_interaction_allowed().unwrap());
            Err::<(), _>(io::Error::other(
                security_framework::base::Error::from_code(-25308),
            ))
        })
        .unwrap_err();
        assert!(super::needs_interaction(&err));
        with_interaction(Interaction::UserInitiated, || {
            assert_eq!(SecKeychain::user_interaction_allowed().unwrap(), before);
            Ok(())
        })
        .unwrap();
    }

    const ITEM_NOT_FOUND: i32 = -25300; // errSecItemNotFound

    pub fn save(id: &str, secret: &[u8]) -> io::Result<()> {
        set_generic_password(SERVICE, id, secret).map_err(io::Error::other)
    }

    pub fn load(id: &str) -> io::Result<Option<Vec<u8>>> {
        match generic_password(PasswordOptions::new_generic_password(SERVICE, id)) {
            Ok(secret) => Ok(Some(secret)),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    pub fn remove(id: &str) -> io::Result<()> {
        match delete_generic_password(SERVICE, id) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::io;
    use futures_lite::future::block_on;
    use oo7::{Secret, dbus::Service};
    use std::collections::HashMap;

    const SERVICE_ATTRIBUTE: &str = "application";
    const ENTRY_ATTRIBUTE: &str = "entry_id";

    pub(crate) fn check_unlocked() -> io::Result<()> {
        block_on(async {
            let service = Service::new().await.map_err(io::Error::other)?;
            let collection = service
                .default_collection()
                .await
                .map_err(io::Error::other)?;
            if collection.is_locked().await.map_err(io::Error::other)? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "The desktop keyring is locked.",
                ));
            }
            Ok(())
        })
    }

    pub fn save(id: &str, secret: &[u8]) -> io::Result<()> {
        block_on(async {
            let service = Service::new().await.map_err(io::Error::other)?;
            let collection = service
                .default_collection()
                .await
                .map_err(io::Error::other)?;
            let attributes = attributes(id);
            collection
                .create_item(
                    "Sonafolio credential",
                    &attributes,
                    Secret::blob(secret),
                    true,
                    None,
                )
                .await
                .map_err(io::Error::other)?;
            Ok(())
        })
    }

    pub fn load(id: &str) -> io::Result<Option<Vec<u8>>> {
        block_on(async {
            let service = Service::new().await.map_err(io::Error::other)?;
            let collection = service
                .default_collection()
                .await
                .map_err(io::Error::other)?;
            let items = collection
                .search_items(&attributes(id))
                .await
                .map_err(io::Error::other)?;
            let Some(item) = items.first() else {
                return Ok(None);
            };
            item.secret()
                .await
                .map(|secret| Some(secret.as_bytes().to_vec()))
                .map_err(io::Error::other)
        })
    }

    pub fn remove(id: &str) -> io::Result<()> {
        block_on(async {
            let service = Service::new().await.map_err(io::Error::other)?;
            let collection = service
                .default_collection()
                .await
                .map_err(io::Error::other)?;
            for item in collection
                .search_items(&attributes(id))
                .await
                .map_err(io::Error::other)?
            {
                item.delete(None).await.map_err(io::Error::other)?;
            }
            Ok(())
        })
    }

    fn attributes(id: &str) -> HashMap<String, String> {
        HashMap::from([
            (SERVICE_ATTRIBUTE.to_owned(), "sonafolio".to_owned()),
            (ENTRY_ATTRIBUTE.to_owned(), id.to_owned()),
        ])
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use super::io;

    pub fn save(_: &str, _: &[u8]) -> io::Result<()> {
        Err(unavailable())
    }

    pub fn load(_: &str) -> io::Result<Option<Vec<u8>>> {
        Err(unavailable())
    }

    pub fn remove(_: &str) -> io::Result<()> {
        Err(unavailable())
    }

    fn unavailable() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "No operating-system credential vault is available.",
        )
    }
}

#[cfg(all(test, any(windows, target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an unlocked account credential vault"]
    fn stores_replaces_and_removes_a_key_in_the_native_vault() {
        struct Entry(String);
        impl Drop for Entry {
            fn drop(&mut self) {
                let _ = remove(&self.0);
            }
        }
        let entry = Entry(format!("test-{}", uuid::Uuid::new_v4()));
        assert!(Interaction::UserInitiated.load(&entry.0).unwrap().is_none());
        save(&entry.0, "synthetic-key").unwrap();
        assert!(
            Interaction::UserInitiated
                .load(&entry.0)
                .unwrap()
                .is_some_and(|s| s == "synthetic-key")
        );
        save(&entry.0, "replacement").unwrap();
        assert!(
            Interaction::UserInitiated
                .load(&entry.0)
                .unwrap()
                .is_some_and(|s| s == "replacement")
        );
        remove(&entry.0).unwrap();
        assert!(Interaction::UserInitiated.load(&entry.0).unwrap().is_none());
    }
}
