//! Obtaining a Roblox Android x86-64 build, verifying it, and handing it to
//! the client's staged APK importer.
//!
//! When Sober is installed, `--update-apk` uses its locally installed build;
//! otherwise it asks APKPure for the newest build. Nothing is installed until
//! [`signature`] proves Roblox's own signing certificate signed the archive —
//! see `certificates.json` for what "Roblox's" means concretely.
//!
//! The pieces, in call order: [`source`] asks the mirror which build is
//! newest and downloads it, [`net`] owns the network policy (https only,
//! allow-listed hosts, redirects followed by hand), [`signature`] checks the
//! result, and the verified files go through `client::import_apks`.

mod net;
mod signature;
mod source;

use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Where the engine lives inside an APK, for whatever host architecture the
/// client was built for.
pub(crate) const LIBRARY_IN_APK: &str = "lib/x86_64/libroblox.so";

pub(crate) const USER_AGENT: &str = concat!("rusty-blox/", env!("CARGO_PKG_VERSION"), " (Linux)");

/// Select an installed or mirrored build, verify its signature, and publish it
/// through [`crate::client::import_apks`].
///
/// The download happens in a staging directory beside the managed install and
/// is removed again afterwards, whatever the outcome: `import_apks` is the
/// only thing that turns staged files into an installation, and until it says
/// otherwise there is no such thing as most of an update.
pub(crate) fn update(managed_dir: &Path) -> Result<String, UpdateError> {
    if crate::client::discover_sober_apks().is_some() {
        eprintln!("Roblox APK: using Sober's installed build");
        import_sober(managed_dir)?;
        return Ok("Sober".into());
    }

    let parent = managed_dir
        .parent()
        .ok_or_else(|| UpdateError::Local("managed APK path has no parent".into()))?;
    fs::create_dir_all(parent)?;
    let staging = parent.join(format!(".roblox-apk-staging-{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir(&staging)?;

    let result = update_into(&staging, managed_dir);
    let _ = fs::remove_dir_all(&staging);
    result
}

fn update_into(staging: &Path, managed_dir: &Path) -> Result<String, UpdateError> {
    let fetch = source::ApkPure;
    let mut progress = |item| match item {
        source::Progress::Asking { endpoint } => {
            eprintln!("Roblox APK: checking {endpoint} for the latest x86-64 build")
        }
        source::Progress::Fetch { file, done, total } => {
            if let Some(total) = total {
                eprintln!("Roblox APK: {file}: {done}/{total} bytes")
            } else {
                eprintln!("Roblox APK: {file}: {done} bytes")
            }
        }
        source::Progress::Verify { file } => {
            eprintln!("Roblox APK: verifying {file}")
        }
    };

    let version = fetch
        .newest(&mut progress)
        .map_err(|e| UpdateError::Source(e.to_string()))?;
    eprintln!("Roblox APK: downloading version {}", version.name);
    let archives = fetch
        .fetch(&version, &net::Cancel::default(), staging, &mut progress)
        .map_err(|e| UpdateError::Source(e.to_string()))?;

    for path in archives.distinct() {
        progress(source::Progress::Verify {
            file: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        });
    }
    let paths = archives
        .distinct()
        .into_iter()
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    verify_apks(&paths)?;

    let base = staging.join("base.apk");
    let split = staging.join("split_config.x86_64.apk");
    let apks: Vec<PathBuf> = if archives.base == archives.split {
        fs::rename(&archives.base, &base)?;
        vec![base]
    } else {
        fs::rename(&archives.base, &base)?;
        fs::rename(&archives.split, &split)?;
        vec![base, split]
    };
    let imported = crate::client::import_apks(&apks, managed_dir)
        .map_err(|error| UpdateError::Local(error.to_string()))?;
    drop(imported);
    Ok(format!("APKPure version {}", version.name))
}

/// Import Sober's installed package only after verifying every APK against
/// Rusty BLOX's pinned Roblox signing certificates.
pub(crate) fn import_sober(
    managed_dir: &Path,
) -> Result<crate::client::ImportedClient, UpdateError> {
    let apks = crate::client::discover_sober_apks()
        .ok_or_else(|| UpdateError::Source("no Sober x86-64 APK was found".into()))?;
    verify_apks(&apks)?;
    crate::client::import_apks(&apks, managed_dir)
        .map_err(|error| UpdateError::Local(error.to_string()))
}

fn verify_apks(apks: &[PathBuf]) -> Result<(), UpdateError> {
    let trusted = signature::pinned();
    if trusted.is_empty() {
        return Err(UpdateError::Rejected(
            "no trusted Roblox APK signing certificates are configured".into(),
        ));
    }
    for path in apks {
        signature::verify_signed_by(path, &trusted)
            .map_err(|error| UpdateError::Rejected(error.to_string()))?;
    }
    Ok(())
}

/// Why an update did not happen, with the distinction that matters to a
/// person staring at the failure: the source failed, the bytes arrived but
/// were rejected, or something local went wrong.
#[derive(Debug)]
pub(crate) enum UpdateError {
    /// The mirror could not be reached, or answered unusably.
    Source(String),
    /// The download arrived intact but Roblox did not sign it.
    Rejected(String),
    /// A local step (staging, importing) failed.
    Local(String),
    Io(std::io::Error),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(error) => write!(f, "Roblox APK source failed: {error}"),
            Self::Rejected(error) => write!(f, "Roblox APK was rejected: {error}"),
            Self::Local(error) => f.write_str(error),
            Self::Io(error) => write!(f, "Roblox APK update failed: {error}"),
        }
    }
}

impl Error for UpdateError {}

impl From<std::io::Error> for UpdateError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
