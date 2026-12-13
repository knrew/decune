use std::{fmt::Write as _, fs, os::unix::fs::PermissionsExt, path::Path};

use anyhow::{Context, Result, bail};
use flate2::{Compression, write::GzEncoder};
use serde::Serialize;
use tar::Builder;
use tempfile::TempDir;

use crate::{
    command::{ChildCommand, cargo_command_with_container_tools, run_command_spec},
    container_tools::{
        BuildOutputMode, check_container_tools, prepare_xtask_container_tools_bundle,
    },
    hash::sha256_file,
    paths::{resolve_dist_dir, target_dir, workspace_relative},
    release::validate_release_version,
};

pub fn dist(
    workspace: &Path,
    target: &str,
    version: &str,
    locked: bool,
    dist_dir: Option<&Path>,
    container_tools_dir: Option<&Path>,
) -> Result<()> {
    let bundle_dir = match container_tools_dir {
        Some(bundle_dir) => {
            let bundle_dir = workspace_relative(workspace, bundle_dir);
            check_container_tools(&bundle_dir)?;
            bundle_dir
        }
        None => prepare_xtask_container_tools_bundle(workspace, locked, BuildOutputMode::Captured)?,
    };

    let command = dist_build_command(workspace, target, locked, &bundle_dir);
    run_command_spec(command, "Failed to build decune release binary")?;

    let binary = target_dir(workspace)
        .join(target)
        .join("dist")
        .join("decune");
    if !binary.is_file() {
        bail!("Missing decune release binary: {}", binary.display());
    }

    let dist_dir = resolve_dist_dir(workspace, dist_dir);
    fs::create_dir_all(&dist_dir)
        .with_context(|| format!("Failed to create dist directory: {}", dist_dir.display()))?;
    let archive_root = format!("decune-v{version}-{target}");
    let staging = TempDir::new_in(&dist_dir).with_context(|| {
        format!(
            "Failed to create dist staging directory: {}",
            dist_dir.display()
        )
    })?;
    let root_dir = staging.path().join(&archive_root);
    fs::create_dir_all(&root_dir).with_context(|| {
        format!(
            "Failed to create archive root directory: {}",
            root_dir.display()
        )
    })?;
    fs::copy(&binary, root_dir.join("decune")).with_context(|| {
        format!(
            "Failed to copy decune release binary: {} -> {}",
            binary.display(),
            root_dir.join("decune").display()
        )
    })?;
    fs::set_permissions(root_dir.join("decune"), fs::Permissions::from_mode(0o755)).with_context(
        || {
            format!(
                "Failed to set decune binary permissions: {}",
                root_dir.join("decune").display()
            )
        },
    )?;
    fs::copy(workspace.join("LICENSE"), root_dir.join("LICENSE"))
        .context("Failed to copy LICENSE into release archive")?;
    if workspace.join("README.md").is_file() {
        fs::copy(workspace.join("README.md"), root_dir.join("README.md"))
            .context("Failed to copy README.md into release archive")?;
    }

    let archive = dist_dir.join(format!("{archive_root}.tar.gz"));
    create_tar_gz(&archive, staging.path(), &archive_root)?;
    validate_archive_paths(&archive, &archive_root)?;
    Ok(())
}

pub fn assemble_dist(dist_dir: &Path, version: &str) -> Result<()> {
    validate_release_version(version)?;
    let manifest = ReleaseManifest {
        schema_version: 1,
        version: version.to_owned(),
        artifacts: dist_archives_for_version(dist_dir, version)?,
    };
    let installer = include_str!("../../scripts/install.sh").replace("__DECUNE_VERSION__", version);
    let json = serde_json::to_string_pretty(&manifest)?;
    let mut sums = String::new();
    for archive in &manifest.artifacts {
        writeln!(sums, "{}  {}", archive.sha256, archive.file)?;
    }
    for (name, contents) in [
        ("install.sh", installer),
        ("release-manifest.json", format!("{json}\n")),
    ] {
        let path = dist_dir.join(name);
        fs::write(&path, contents)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        writeln!(sums, "{}  {name}", sha256_file(&path)?)?;
    }
    fs::write(dist_dir.join("SHA256SUMS"), sums)
        .with_context(|| format!("Failed to write {}", dist_dir.join("SHA256SUMS").display()))
}

fn dist_build_command(
    workspace: &Path,
    target: &str,
    locked: bool,
    bundle_dir: &Path,
) -> ChildCommand {
    let mut command = cargo_command_with_container_tools(workspace, bundle_dir).args([
        "build",
        "--profile",
        "dist",
        "--target",
        target,
        "-p",
        "decune",
    ]);
    if locked {
        command = command.arg("--locked");
    }
    command
}

fn create_tar_gz(archive: &Path, staging: &Path, archive_root: &str) -> Result<()> {
    let file = fs::File::create(archive)
        .with_context(|| format!("Failed to create release archive: {}", archive.display()))?;
    let encoder = GzEncoder::new(file, Compression::default());
    let mut tar = Builder::new(encoder);
    tar.append_dir_all(archive_root, staging.join(archive_root))
        .with_context(|| format!("Failed to write release archive: {}", archive.display()))?;
    tar.finish()
        .with_context(|| format!("Failed to finish release archive: {}", archive.display()))?;
    Ok(())
}

fn validate_archive_paths(archive: &Path, archive_root: &str) -> Result<()> {
    let file = fs::File::open(archive).with_context(|| {
        format!(
            "Failed to open release archive for validation: {}",
            archive.display()
        )
    })?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive_reader = tar::Archive::new(decoder);
    for entry in archive_reader.entries()? {
        let entry = entry?;
        let path = entry.path()?;
        if !path.starts_with(archive_root) {
            bail!(
                "Release archive contains path outside archive root: {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn dist_archives_for_version(dist_dir: &Path, version: &str) -> Result<Vec<ReleaseArtifact>> {
    let mut archives = Vec::new();
    for target in [
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-musl",
        "x86_64-apple-darwin",
        "x86_64-unknown-linux-musl",
    ] {
        let file = format!("decune-v{version}-{target}.tar.gz");
        let path = dist_dir.join(&file);
        if path
            .try_exists()
            .with_context(|| format!("Failed to check {}", path.display()))?
        {
            archives.push(ReleaseArtifact {
                file,
                target: target.to_owned(),
                sha256: sha256_file(&path)?,
            });
        }
    }
    if archives.is_empty() {
        bail!(
            "No release archives found in dist directory: {}",
            dist_dir.display()
        );
    }
    Ok(archives)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseManifest {
    schema_version: u32,
    version: String,
    artifacts: Vec<ReleaseArtifact>,
}

#[derive(Debug, Serialize)]
struct ReleaseArtifact {
    file: String,
    target: String,
    sha256: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container_tools::default_xtask_container_tools_bundle_dir;

    #[test]
    fn dist_build_command_accepts_explicit_container_tools_dir() {
        let workspace = Path::new("/workspace/decune");
        let bundle_dir = Path::new("/tmp/container-tools-bundle");

        let command = dist_build_command(workspace, "x86_64-unknown-linux-musl", true, bundle_dir);

        assert_eq!(
            command.env.get("DECUNE_CONTAINER_TOOLS_BUNDLE"),
            Some(&std::ffi::OsString::from("required"))
        );
        assert_eq!(
            command.env.get("DECUNE_CONTAINER_TOOLS_BUNDLE_DIR"),
            Some(&bundle_dir.as_os_str().to_owned())
        );
        assert_eq!(
            command.args,
            [
                "build",
                "--profile",
                "dist",
                "--target",
                "x86_64-unknown-linux-musl",
                "-p",
                "decune",
                "--locked",
            ]
        );
    }

    #[test]
    fn dist_build_command_uses_prepared_container_tools_dir() {
        let workspace = Path::new("/workspace/decune");
        let bundle_dir = default_xtask_container_tools_bundle_dir(workspace);

        let command =
            dist_build_command(workspace, "x86_64-unknown-linux-musl", false, &bundle_dir);

        assert_eq!(
            command.env.get("DECUNE_CONTAINER_TOOLS_BUNDLE"),
            Some(&std::ffi::OsString::from("required"))
        );
        assert_eq!(
            command.env.get("DECUNE_CONTAINER_TOOLS_BUNDLE_DIR"),
            Some(&bundle_dir.as_os_str().to_owned())
        );
    }

    #[test]
    fn assemble_dist_lists_only_matching_archives_and_checksums_all_assets() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let linux = "decune-v1.2.3-x86_64-unknown-linux-musl.tar.gz";
        let mac = "decune-v1.2.3-aarch64-apple-darwin.tar.gz";
        fs::write(dir.join(linux), b"linux").unwrap();
        fs::write(dir.join(mac), b"mac").unwrap();
        for name in [
            "decune-v1.2.3-rc.1-x86_64-unknown-linux-musl.tar.gz",
            "decune-v2.0.0-x86_64-unknown-linux-musl.tar.gz",
            "notes.txt",
        ] {
            fs::write(dir.join(name), b"unrelated").unwrap();
        }

        assemble_dist(dir, "1.2.3").unwrap();

        let mac_hash = sha256_file(&dir.join(mac)).unwrap();
        let linux_hash = sha256_file(&dir.join(linux)).unwrap();
        let manifest = dir.join("release-manifest.json");
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "schemaVersion": 1,
                "version": "1.2.3",
                "artifacts": [
                    {"file": mac, "target": "aarch64-apple-darwin", "sha256": mac_hash},
                    {"file": linux, "target": "x86_64-unknown-linux-musl", "sha256": linux_hash},
                ]
            })
        );
        let installer = dir.join("install.sh");
        assert_eq!(
            fs::read_to_string(dir.join("SHA256SUMS")).unwrap(),
            format!(
                "{mac_hash}  {mac}\n{linux_hash}  {linux}\n{}  install.sh\n{}  release-manifest.json\n",
                sha256_file(&installer).unwrap(),
                sha256_file(&manifest).unwrap(),
            )
        );
        let help = std::process::Command::new("sh")
            .arg(installer)
            .arg("--help")
            .output()
            .unwrap();
        assert!(help.status.success());
        let stdout = String::from_utf8(help.stdout).unwrap();
        assert!(stdout.contains("decune 1.2.3"));
        assert!(!stdout.contains("--version"));
    }

    #[test]
    fn assemble_dist_rejects_invalid_versions_before_rendering_the_installer() {
        let temp = TempDir::new().unwrap();
        let version = "1.2.3-$(false)";
        let archive = format!("decune-v{version}-x86_64-unknown-linux-musl.tar.gz");
        fs::write(temp.path().join(archive), b"archive").unwrap();

        let error = assemble_dist(temp.path(), version).unwrap_err();
        assert!(error.to_string().contains("Release version"));
        assert!(!temp.path().join("install.sh").exists());
    }
}
