//! One device per login keyring. The agent holds the runtime lock while
//! using this store. Never request an unlock or fall back to a session key.

use std::collections::HashMap;
use std::sync::Mutex;

use base64::prelude::{BASE64_STANDARD, Engine as _};
use gio::Cancellable;
use libsecret::prelude::*;
use libsecret::{Collection, CollectionFlags, Item, ItemCreateFlags, SearchFlags, Service, Value};
use zeroize::Zeroizing;

use super::{IdentityStoreError, PeerIdentityStore};
use IdentityStoreError::{InvalidData, Keyring};

static CREATION: Mutex<()> = Mutex::new(());

pub struct SecretServiceIdentityStore(Collection);

fn attributes() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("service", "ch.lkmc.foldover.peer-identity"),
        ("account", "local-device"),
    ])
}

impl SecretServiceIdentityStore {
    pub fn open() -> Result<Self, IdentityStoreError> {
        let service = Service::sync(libsecret::ServiceFlags::OPEN_SESSION, Cancellable::NONE)
            .map_err(|_| Keyring)?;
        let collection = Collection::for_alias_sync(
            Some(&service),
            "default",
            CollectionFlags::NONE,
            Cancellable::NONE,
        )
        .map_err(|_| Keyring)?
        .ok_or(Keyring)?;
        if collection.is_locked() {
            return Err(Keyring);
        }
        Ok(Self(collection))
    }
}

impl PeerIdentityStore for SecretServiceIdentityStore {
    fn read(&self) -> Result<Option<Zeroizing<Vec<u8>>>, IdentityStoreError> {
        let items = self
            .0
            .search_sync(
                None,
                attributes(),
                SearchFlags::ALL | SearchFlags::LOAD_SECRETS,
                Cancellable::NONE,
            )
            .map_err(|_| Keyring)?;
        if self.0.is_locked() {
            return Err(Keyring);
        }
        let item = match items.as_slice() {
            [] => return Ok(None),
            [item] if item.is_locked() => return Err(Keyring),
            [item] => item,
            _ => return Err(InvalidData),
        };
        let encoded = Zeroizing::new(item.secret().ok_or(Keyring)?.get());
        let data = BASE64_STANDARD.decode(&*encoded).map_err(|_| InvalidData)?;
        Ok(Some(Zeroizing::new(data)))
    }

    fn create_if_absent(&self, bytes: &[u8]) -> Result<(), IdentityStoreError> {
        let _guard = CREATION.lock().map_err(|_| Keyring)?;
        if self.read()?.is_some() {
            return Ok(());
        }
        // The binding takes UTF-8. Only the secret value contains the
        // encoded certificate and key. Never replace a concurrent item.
        let encoded = Zeroizing::new(BASE64_STANDARD.encode(bytes));
        let value = Value::new(&encoded, "text/plain");
        Item::create_sync(
            &self.0,
            None,
            attributes(),
            "Foldover device identity",
            &value,
            ItemCreateFlags::NONE,
            Cancellable::NONE,
        )
        .map_err(|_| Keyring)?;
        Ok(())
    }
}
