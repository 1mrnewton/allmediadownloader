//! Puts the icon and the version into a program for Windows, which shows them.
//! A program can't be signed without a version. The build scripts of the two
//! apps have this file as a module; for other systems it does nothing.

use std::{env, error::Error, fs, path::Path};

/// As the build scripts see it, which run in the folder of their app.
const ICON: &str = "../../packaging/windows/icon/AllMedia.ico";

/// For the program `file`. `about` is what Windows calls it, in "Open with"
/// and in the Task Manager.
pub(crate) fn embed(file: &str, about: &str) -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }
    let path = Path::new(&env::var("OUT_DIR")?).join("program.rc");
    fs::write(&path, source(file, about))?;
    compile(&path)
}

/// What a resource compiler reads.
fn source(file: &str, about: &str) -> String {
    let company = env!("CARGO_PKG_AUTHORS");
    let version = env!("CARGO_PKG_VERSION");
    let numbers = concat!(
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0"
    );
    // gpui looks for the icon with the number 1. 0x40004 is Windows, and 1 is
    // a program. 0409 and 04B0 are English and Unicode.
    format!(
        r#"1 ICON "{ICON}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "{company}"
      VALUE "FileDescription", "{about}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{file}"
      VALUE "OriginalFilename", "{file}"
      VALUE "ProductName", "All Media Downloader"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 0x04B0
  END
END
"#
    )
}

#[cfg(any(windows, feature = "cross-resource"))]
fn compile(source: &Path) -> Result<(), Box<dyn Error>> {
    let done = embed_resource::compile(source, embed_resource::NONE);
    if cfg!(feature = "cross-resource") {
        // Somebody has asked for it.
        done.manifest_required()?;
    } else {
        // A computer without a resource compiler still builds the program.
        // package.ps1 says when the version is missing.
        done.manifest_optional()?;
    }
    Ok(())
}

/// Cargo picks the crates of a build script by the computer that builds, not
/// by the one that is built for. So here the crate is missing.
#[cfg(not(any(windows, feature = "cross-resource")))]
fn compile(_: &Path) -> Result<(), Box<dyn Error>> {
    println!(
        "cargo:warning=without `--features cross-resource` this program has no icon and no version"
    );
    Ok(())
}
