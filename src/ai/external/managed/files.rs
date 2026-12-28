//! The files of an installation. All of it blocks, so it runs on a thread for that.
#![expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "The readers of archives are synchronous, and the callers use spawn_blocking"
)]
use std::{
    fs::{self, File},
    io::{self, BufReader, Read},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use tar::Archive;
use zip::ZipArchive;

/// The most that one archive may unpack to.
const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;

/// What an archive holds, which decides what is taken from it and where that goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Node,
    /// A package with this name, which the adapter is or needs.
    Module(&'static str),
    Claude,
    Codex,
}

/// Unpacks the archives and gives the result its name.
pub(super) fn put(
    folder: &Path,
    prefix: &str,
    work: &Path,
    archives: &[(Part, PathBuf)],
) -> Result<()> {
    let new = work.join("new");
    for (part, archive) in archives {
        unpack(*part, archive, &new)?;
        fs::remove_file(archive)?;
    }
    if folder.try_exists()? {
        fs::remove_dir_all(folder)?;
    }
    fs::rename(&new, folder)?;
    let root = folder.parent().context("a folder without a parent")?;
    for other in installed(root, prefix)? {
        if other != folder
            && let Err(error) = fs::remove_dir_all(&other)
        {
            tracing::warn!(%error, "an old version of an agent was not removed");
        }
    }
    Ok(())
}

/// The folders of all versions of one agent.
fn installed(root: &Path, prefix: &str) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut folders = Vec::new();
    for entry in entries {
        let entry = entry?;
        let is_ours = entry.file_name().to_string_lossy().starts_with(prefix);
        if is_ours && entry.file_type()?.is_dir() {
            folders.push(entry.path());
        }
    }
    Ok(folders)
}

/// Removes the folders of all versions of one agent.
pub(super) fn clear(root: &Path, prefix: &str) -> Result<()> {
    for folder in installed(root, prefix)? {
        fs::remove_dir_all(folder)?;
    }
    Ok(())
}

/// Where a file of an archive goes, or nothing if it is not needed. Every archive has one folder
/// around its content.
fn place(part: Part, path: &Path) -> Option<PathBuf> {
    let names = path.components().map(|component| match component {
        Component::Normal(name) => name.to_str(),
        _ => None,
    });
    let names = names.collect::<Option<Vec<_>>>()?;
    let (_, inner) = names.split_first()?;
    let own: PathBuf = match (part, inner) {
        (Part::Node, ["bin", "node"]) => "node/node".into(),
        (Part::Node, ["node.exe"]) => "node/node.exe".into(),
        (Part::Node, ["LICENSE"]) => "node/LICENSE".into(),
        (Part::Module(name), [_, ..]) => Path::new("node_modules")
            .join(name)
            .join(inner.iter().collect::<PathBuf>()),
        (Part::Claude, [name @ ("claude" | "claude.exe" | "LICENSE.md")]) => {
            Path::new("vendor").join(name)
        }
        (Part::Codex, ["vendor", inner @ ..]) if !inner.is_empty() => {
            Path::new("vendor").join(inner.iter().collect::<PathBuf>())
        }
        _ => return None,
    };
    Some(own)
}

fn unpack(part: Part, archive: &Path, folder: &Path) -> Result<()> {
    let mut file = BufReader::new(File::open(archive)?);
    let mut start = [0; 2];
    file.read_exact(&mut start)?;
    let file = BufReader::new(File::open(archive)?);
    let mut left = MAX_UNPACKED;
    if start == *b"PK" {
        let mut archive = ZipArchive::new(file)?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            let target = entry.enclosed_name().and_then(|path| place(part, &path));
            if let Some(target) = target.filter(|_| entry.is_file()) {
                write(&mut entry, &folder.join(target), true, &mut left)?;
            }
        }
        return Ok(());
    }
    let mut archive = Archive::new(GzDecoder::new(file));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let target = place(part, &entry.path()?);
        // A link could lead out of the folder, and none of the archives needs one.
        if let Some(target) = target.filter(|_| entry.header().entry_type().is_file()) {
            let can_run = entry.header().mode()? & 0o111 != 0;
            write(&mut entry, &folder.join(target), can_run, &mut left)?;
        }
    }
    Ok(())
}

/// Writes one file, and takes its size from what is `left`.
fn write(from: &mut impl Read, path: &Path, can_run: bool, left: &mut u64) -> Result<()> {
    fs::create_dir_all(path.parent().context("a file without a folder")?)?;
    let mut file = File::create_new(path)?;
    let written = io::copy(&mut from.take(left.saturating_add(1)), &mut file)?;
    *left = left.checked_sub(written).context("too much content")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = if can_run { 0o755 } else { 0o644 };
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = can_run;
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Write as _;

    use flate2::{Compression, write::GzEncoder};
    use tar::{Builder, EntryType, Header};
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;

    /// An archive with a file that can run for each name. `../` stays in a name as it is.
    pub(in super::super) fn tarball(names: &[&str]) -> Result<Vec<u8>> {
        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut add = |name: &str, kind: EntryType, body: &[u8]| {
            let mut header = Header::new_gnu();
            let bytes = header.as_gnu_mut().context("not a GNU header")?;
            for (to, from) in bytes.name.iter_mut().zip(name.bytes()) {
                *to = from;
            }
            header.set_entry_type(kind);
            header.set_size(u64::try_from(body.len())?);
            header.set_mode(0o755);
            header.set_cksum();
            archive.append(&header, body)?;
            Ok::<_, anyhow::Error>(())
        };
        for name in names {
            add(name, EntryType::Regular, name.as_bytes())?;
        }
        add("package/vendor/link", EntryType::Symlink, b"")?;
        Ok(archive.into_inner()?.finish()?)
    }

    pub(in super::super) fn names(root: &Path) -> Result<Vec<String>> {
        let entries = fs::read_dir(root)?.collect::<io::Result<Vec<_>>>()?;
        let names = entries.iter().map(|entry| entry.file_name());
        let names = names.map(|name| name.to_string_lossy().into_owned());
        let mut names = names.collect::<Vec<_>>();
        names.sort();
        Ok(names)
    }

    #[test]
    fn test_should_read_the_archive_of_windows() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let archive = folder.path().join("node.zip");
        let mut zip = ZipWriter::new(File::create(&archive)?);
        for name in ["node-v1/node.exe", "node-v1/npm.cmd", "../node.exe"] {
            zip.start_file(name, SimpleFileOptions::default())?;
            zip.write_all(name.as_bytes())?;
        }
        zip.finish()?;
        let new = folder.path().join("new");
        unpack(Part::Node, &archive, &new)?;
        let node = new.join("node");
        assert_eq!(names(&node)?, ["node.exe"]);
        assert_eq!(
            fs::read_to_string(node.join("node.exe"))?,
            "node-v1/node.exe"
        );
        Ok(())
    }

    #[test]
    fn test_should_stop_an_archive_that_unpacks_to_too_much() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let mut left = 10;
        let mut write = |name: &str| {
            let path = folder.path().join(name);
            write(&mut io::repeat(0).take(6), &path, false, &mut left)
        };
        write("first")?;
        assert!(write("second").is_err());
        Ok(())
    }
}
