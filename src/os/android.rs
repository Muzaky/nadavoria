//! Android's side of `os`: what Java does for it is in `bridge`.

use std::{fs, path::Path};

use super::Site;
use crate::{error::Result, spotify};

mod bridge;
pub use self::bridge::{awake, background, cover, hide, install, open, seal, share, show, unseal};

/// Opens the site's sign-in and waits for its cookies.
pub fn sign_in(site: Site, _data: &Path) -> Result<String> {
    bridge::sign_in(site)
}

/// Deletes what the sign-in kept. `false` when something is left.
pub fn forget(site: Site, data: &Path) -> bool {
    bridge::forget(site);
    if site == Site::YouTube {
        return true;
    }
    let folder = data.join(spotify::FOLDER);
    let _ = fs::remove_dir_all(&folder);
    !folder.exists()
}
