use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

type BuildResult<T> = Result<T, Box<dyn std::error::Error>>;

const PACKAGE_VERSION_PLACEHOLDER: &str = "@PACKAGE_VERSION@";
const PRODUCT_NAME: &str = "Hulk-Smash";

const HELPER_PAYLOAD_ENV: &str = "HULK_HELPER_EXE";
const WEBVIEW2_LOADER_ENV: &str = "WEBVIEW2_LOADER_DLL";
const LDB_MSI_ENV: &str = "LDB_MSI";

const RESOURCE_ID_HELPER: u16 = 101;
const RESOURCE_ID_WEBVIEW2_LOADER: u16 = 102;
const RESOURCE_ID_LDB_MSI: u16 = 103;

const MISSING_HELPER_ERROR: &str = "HULK_HELPER_EXE must point to the built hulk-helper.exe when building hulk-setup.exe. Build hulk-helper first, then set HULK_HELPER_EXE to its path (see assets/payloads/README.md).";

fn main() -> BuildResult<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/setup.manifest");
    println!("cargo:rerun-if-changed=assets/helper.manifest");

    for variable in [HELPER_PAYLOAD_ENV, WEBVIEW2_LOADER_ENV, LDB_MSI_ENV] {
        println!("cargo:rerun-if-env-changed={variable}");
    }

    let package_version = env::var("CARGO_PKG_VERSION")?;
    let file_version = windows_file_version(&package_version)?;
    let dotted_version = dotted_version(file_version);

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?);
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set by Cargo")?);

    let rendered_setup_manifest = render_manifest(
        &manifest_dir.join("assets/setup.manifest"),
        &dotted_version,
        &out_dir.join("setup.manifest"),
    )?;
    let rendered_helper_manifest = render_manifest(
        &manifest_dir.join("assets/helper.manifest"),
        &dotted_version,
        &out_dir.join("helper.manifest"),
    )?;

    let helper_payload = optional_payload(HELPER_PAYLOAD_ENV, &manifest_dir)?;
    let webview2_loader = optional_payload(WEBVIEW2_LOADER_ENV, &manifest_dir)?;
    let ldb_msi = optional_payload(LDB_MSI_ENV, &manifest_dir)?;

    for payload in [&helper_payload, &webview2_loader, &ldb_msi]
        .into_iter()
        .flatten()
    {
        println!("cargo:rerun-if-changed={}", payload.display());
    }

    let mut helper_rc = String::new();
    append_manifest(&mut helper_rc, &rendered_helper_manifest)?;
    append_version_info(
        &mut helper_rc,
        "hulk-helper",
        "hulk-helper.exe",
        "Hulk-Smash Helper",
        file_version,
        &dotted_version,
    );

    let mut setup_rc = String::new();
    append_manifest(&mut setup_rc, &rendered_setup_manifest)?;
    append_version_info(
        &mut setup_rc,
        "hulk-setup",
        "hulk-setup.exe",
        "Hulk-Smash Setup",
        file_version,
        &dotted_version,
    );
    if let Some(path) = &helper_payload {
        append_rcdata(&mut setup_rc, RESOURCE_ID_HELPER, path)?;
    }
    if let Some(path) = &webview2_loader {
        append_rcdata(&mut setup_rc, RESOURCE_ID_WEBVIEW2_LOADER, path)?;
    }
    if let Some(path) = &ldb_msi {
        append_rcdata(&mut setup_rc, RESOURCE_ID_LDB_MSI, path)?;
    }

    let helper_rc_path = out_dir.join("hulk-helper.rc");
    let setup_rc_path = out_dir.join("hulk-setup.rc");
    fs::write(&helper_rc_path, helper_rc)?;
    fs::write(&setup_rc_path, setup_rc)?;

    // Included only by src/bin/hulk-setup.rs. This keeps the helper build free
    // of a bootstrap cycle while making the setup payload slot mandatory.
    let setup_payload_marker = out_dir.join("setup_payload.rs");
    if helper_payload.is_some() {
        fs::write(
            &setup_payload_marker,
            "// HULK_HELPER_EXE was verified and embedded as RCDATA 101.\n",
        )?;
    } else {
        fs::write(
            &setup_payload_marker,
            format!("compile_error!(\"{MISSING_HELPER_ERROR}\");\n"),
        )?;
    }

    embed_resource::compile_for(&helper_rc_path, ["hulk-helper"], embed_resource::NONE)
        .manifest_required()
        .map_err(|error| format!("failed to compile hulk-helper Windows resources: {error}"))?;
    embed_resource::compile_for(&setup_rc_path, ["hulk-setup"], embed_resource::NONE)
        .manifest_required()
        .map_err(|error| format!("failed to compile hulk-setup Windows resources: {error}"))?;

    suppress_mingw_default_manifest(&out_dir)?;

    Ok(())
}

/// MinGW-w64 GCC 16.2 drivers add `default-manifest.o` automatically. Linking
/// our manifest resource alongside that object fails with
/// `.rsrc merge failure: multiple non-default manifests`. Generate a private
/// copy of the driver's specs without that object and pass it to the linker.
/// Nothing in the installed toolchain is modified.
fn suppress_mingw_default_manifest(out_dir: &Path) -> BuildResult<()> {
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return Ok(());
    }

    let gcc =
        env::var_os("RUSTC_LINKER").unwrap_or_else(|| OsString::from("x86_64-w64-mingw32-gcc"));
    let output = Command::new(&gcc)
        .arg("-dumpspecs")
        .output()
        .map_err(|error| {
            format!(
                "failed to run {} -dumpspecs: {error}",
                Path::new(&gcc).display()
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "{} -dumpspecs failed with status {}: {}",
            Path::new(&gcc).display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }

    let specs = String::from_utf8(output.stdout).map_err(|error| {
        format!(
            "{} -dumpspecs returned non-UTF-8 output: {error}",
            Path::new(&gcc).display()
        )
    })?;
    const DEFAULT_MANIFEST_SPEC: &str = "%{!shared:%:if-exists(default-manifest.o%s)}";
    if !specs.contains(DEFAULT_MANIFEST_SPEC) {
        return Ok(());
    }

    let specs_path = out_dir.join("mingw-no-default-manifest.specs");
    fs::write(&specs_path, specs.replacen(DEFAULT_MANIFEST_SPEC, "", 1))?;
    let link_arg = format!("-specs={}", specs_path.to_string_lossy().replace('\\', "/"));
    for binary in ["hulk-helper", "hulk-setup"] {
        println!("cargo:rustc-link-arg-bin={binary}={link_arg}");
    }

    Ok(())
}

fn windows_file_version(package_version: &str) -> BuildResult<[u16; 4]> {
    let core = package_version
        .split(['-', '+'])
        .next()
        .unwrap_or(package_version);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return Err(format!(
            "Cargo package version {package_version:?} must have MAJOR.MINOR.PATCH numeric form"
        )
        .into());
    }

    let mut version = [0_u16; 4];
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!(
                "Cargo package version {package_version:?} contains a non-numeric component"
            )
            .into());
        }
        version[index] = part.parse::<u16>().map_err(|_| {
            format!(
                "Cargo package version component {part:?} exceeds the Windows 16-bit version limit"
            )
        })?;
    }
    Ok(version)
}

fn dotted_version(version: [u16; 4]) -> String {
    format!(
        "{}.{}.{}.{}",
        version[0], version[1], version[2], version[3]
    )
}

fn render_manifest(template: &Path, version: &str, output: &Path) -> BuildResult<PathBuf> {
    let source = fs::read_to_string(template)
        .map_err(|error| format!("failed to read {}: {error}", template.display()))?;
    if !source.contains(PACKAGE_VERSION_PLACEHOLDER) {
        return Err(format!(
            "{} is missing the {PACKAGE_VERSION_PLACEHOLDER} placeholder",
            template.display()
        )
        .into());
    }
    fs::write(output, source.replace(PACKAGE_VERSION_PLACEHOLDER, version))
        .map_err(|error| format!("failed to write {}: {error}", output.display()))?;
    Ok(output.to_path_buf())
}

fn optional_payload(variable: &str, manifest_dir: &Path) -> BuildResult<Option<PathBuf>> {
    let Some(raw_value) = env::var_os(variable) else {
        return Ok(None);
    };
    if raw_value.is_empty() {
        return Err(format!("{variable} is set but empty; unset it or provide a file path").into());
    }

    let candidate = PathBuf::from(raw_value);
    let candidate = if candidate.is_absolute() {
        candidate
    } else {
        manifest_dir.join(candidate)
    };
    let path = std::path::absolute(&candidate)
        .map_err(|error| format!("invalid {variable} path {}: {error}", candidate.display()))?;
    if !path.is_file() {
        return Err(format!(
            "{variable} does not name an existing file: {}",
            path.display()
        )
        .into());
    }
    Ok(Some(path))
}

fn append_manifest(rc: &mut String, manifest: &Path) -> BuildResult<()> {
    writeln!(rc, "1 24 \"{}\"", rc_path(manifest)?)?;
    Ok(())
}

fn append_version_info(
    rc: &mut String,
    internal_name: &str,
    original_filename: &str,
    file_description: &str,
    version: [u16; 4],
    dotted_version: &str,
) {
    let [major, minor, patch, build] = version;
    writeln!(
        rc,
        r#"1 VERSIONINFO
FILEVERSION {major},{minor},{patch},{build}
PRODUCTVERSION {major},{minor},{patch},{build}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "{PRODUCT_NAME}"
      VALUE "FileDescription", "{file_description}"
      VALUE "FileVersion", "{dotted_version}"
      VALUE "InternalName", "{internal_name}"
      VALUE "OriginalFilename", "{original_filename}"
      VALUE "ProductName", "{PRODUCT_NAME}"
      VALUE "ProductVersion", "{dotted_version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END"#
    )
    .expect("writing version resource to a String cannot fail");
}

fn append_rcdata(rc: &mut String, resource_id: u16, payload: &Path) -> BuildResult<()> {
    writeln!(rc, "{resource_id} RCDATA \"{}\"", rc_path(payload)?)?;
    Ok(())
}

fn rc_path(path: &Path) -> BuildResult<String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("resource path is not valid UTF-8: {}", path.display()))?;
    if text.contains(['"', '\r', '\n']) {
        return Err(format!("resource path contains an unsupported character: {text:?}").into());
    }
    Ok(text.replace('\\', "/"))
}
