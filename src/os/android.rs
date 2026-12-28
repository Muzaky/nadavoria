//! Android's side of `os`. Not there yet.

use std::{fs, io, path::Path};

use super::Site;
use crate::{
    error::{Error, Result},
    spotify,
};

const NOT_YET: &str = "Not on this device yet.";

fn not_yet<T>() -> Result<T> {
    Err(Error::Refused(NOT_YET.into()))
}

pub fn seal(_plain: &[u8]) -> Result<Vec<u8>> {
    not_yet()
}

pub fn unseal(_sealed: &[u8]) -> Result<Vec<u8>> {
    not_yet()
}

/// Opens the site's sign-in and waits for its cookies.
pub fn sign_in(_site: Site, _data: &Path) -> Result<String> {
    not_yet()
}

/// Deletes what the sign-in kept. `false` when something is left.
pub fn forget(site: Site, data: &Path) -> bool {
    if site == Site::YouTube {
        return true;
    }
    let folder = data.join(spotify::FOLDER);
    let _ = fs::remove_dir_all(&folder);
    !folder.exists()
}

/// Hands a downloaded APK to Android, which asks the user and installs it.
pub fn install(_apk: &Path) -> Result<()> {
    not_yet()
}

/// Shows a page or a folder in the program that is for it.
pub fn open(_what: &str) -> io::Result<()> {
    Err(io::Error::other(NOT_YET))
}

/// Leaves the app running behind the home screen.
pub fn background() {}
