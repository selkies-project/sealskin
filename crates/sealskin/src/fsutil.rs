// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Paths as Python's `os.path` resolves them, for the checks the Python server makes with them,
//! and the Python server's `fsutil`: files opened, made, moved, and removed inside a directory
//! that its user's sessions also write, so no link swapped in after a check takes them elsewhere.

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, open, openat, readlink, renameat};
use nix::sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, fstatat};
use nix::unistd::{UnlinkatFlags, linkat, unlinkat};

/// `os.path.abspath`: absolute against the working directory, `.` and `..` resolved by name.
#[must_use]
pub fn abspath(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::from("/");
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

/// `os.path.realpath`: [`abspath`] with every link of the part that exists resolved, the part
/// that does not exist yet kept as it is.
#[must_use]
pub fn realpath(path: &Path) -> PathBuf {
    let absolute = abspath(path);
    let mut existing = absolute.clone();
    let mut rest = Vec::new();
    loop {
        if let Ok(resolved) = std::fs::canonicalize(&existing) {
            let mut out = resolved;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (
            existing.file_name().map(std::ffi::OsStr::to_os_string),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return absolute,
        }
    }
}

/// `fsutil.safe_join`: `parts` joined onto `base` and resolved, none where that leaves `base`.
#[must_use]
pub fn safe_join(base: &Path, parts: &[&str]) -> Option<PathBuf> {
    let mut joined = base.to_path_buf();
    for part in parts {
        joined.push(part);
    }
    let root = realpath(base);
    let resolved = realpath(&joined);
    resolved.starts_with(&root).then_some(resolved)
}

/// `os.path.normpath` on a POSIX path: `.` and doubled slashes dropped, `..` taken against the
/// part before it, two leading slashes kept, `.` for nothing.
#[must_use]
pub fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let leading = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else {
        usize::from(path.starts_with('/'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if leading == 0 && parts.last().is_none_or(|last| *last == "..") => {
                parts.push(part);
            }
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let joined = format!("{}{}", "/".repeat(leading), parts.join("/"));
    if joined.is_empty() {
        ".".into()
    } else {
        joined
    }
}

/// `os.path.basename`: what follows the last `/`.
#[must_use]
pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `os.path.splitext`: the name and its extension, leading dots no extension's.
#[must_use]
pub fn splitext(name: &str) -> (&str, &str) {
    let start = name.len() - name.trim_start_matches('.').len();
    match name[start..].rfind('.') {
        Some(dot) => name.split_at(start + dot),
        None => (name, ""),
    }
}

/// Why a path could not be taken: it leads out of the directory it must lie in, or the system
/// refused.
#[derive(Debug)]
pub enum Refusal {
    /// The path, or what was opened through it, lies outside the directory.
    Outside,
    /// The system's error.
    Io(io::Error),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Outside => {
                formatter.write_str("The path is outside the directory it must lie in.")
            }
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Errno> for Refusal {
    fn from(errno: Errno) -> Self {
        Self::Io(io::Error::from(errno))
    }
}

/// `fsutil.resolve_within`: the real path of `path`, which must be `base` or lie inside it.
///
/// # Errors
///
/// [`Refusal::Outside`] where it does not.
pub fn resolve_within(base: &Path, path: &Path) -> Result<PathBuf, Refusal> {
    let root = realpath(base);
    let resolved = realpath(path);
    if resolved.starts_with(&root) {
        Ok(resolved)
    } else {
        Err(Refusal::Outside)
    }
}

/// `fsutil.open_within`: `path` opened, never through a link in its last place, and the object
/// the kernel opened held to `base` before a byte goes through it.
///
/// # Errors
///
/// [`Refusal::Outside`] for an object outside `base`, the open's error otherwise.
pub fn open_within(base: &Path, path: &Path, flags: OFlag, mode: u32) -> Result<OwnedFd, Refusal> {
    // O_NONBLOCK: a FIFO swapped in for the file would hold the thread until someone wrote to it.
    let fd = open(
        path,
        flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::from_bits_truncate(mode),
    )?;
    let opened = readlink(format!("/proc/self/fd/{}", fd.as_raw_fd()).as_str())
        .map_err(|_| Refusal::Outside)?;
    resolve_within(base, Path::new(&opened))?;
    Ok(fd)
}

/// A directory opened as [`open_within`] opens it.
///
/// # Errors
///
/// As [`open_within`].
pub fn open_directory_within(base: &Path, path: &Path) -> Result<OwnedFd, Refusal> {
    open_within(base, path, OFlag::O_RDONLY | OFlag::O_DIRECTORY, 0o644)
}

/// `fsutil.open_parent_within`: the directory holding `path`, opened as [`open_within`] opens
/// it, and `path`'s last part, which the caller acts on relative to it.
///
/// # Errors
///
/// As [`open_within`]; `base`'s own parent lies outside it.
pub fn open_parent_within(base: &Path, path: &Path) -> Result<(OwnedFd, OsString), Refusal> {
    let normalized = normpath(&path.to_string_lossy());
    let (parent, name) = match normalized.rfind('/') {
        Some(0) => ("/", &normalized[1..]),
        Some(slash) => (&normalized[..slash], &normalized[slash + 1..]),
        None => ("", normalized.as_str()),
    };
    let fd = open_directory_within(base, Path::new(parent))?;
    Ok((fd, OsString::from(name)))
}

/// `fsutil.create_exclusive`: `filename`, or the first free `name-N.ext`, made in the directory
/// `dir_fd` by the create itself, past a link already holding a name.
///
/// # Errors
///
/// The create's error other than the name being taken.
pub fn create_exclusive(
    dir_fd: impl AsFd,
    filename: &str,
    mode: u32,
) -> io::Result<(OwnedFd, String)> {
    let (name, ext) = splitext(filename);
    let mut candidate = filename.to_owned();
    let mut counter = 0;
    loop {
        match openat(
            dir_fd.as_fd(),
            candidate.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(mode),
        ) {
            Ok(fd) => return Ok((fd, candidate)),
            Err(Errno::EEXIST) => {
                counter += 1;
                candidate = format!("{name}-{counter}{ext}");
            }
            Err(errno) => return Err(errno.into()),
        }
    }
}

/// `fsutil.place_file`: the file `source` moved into `directory`, inside `base`, under
/// `filename` or its next free variant, renamed within the opened directory or copied into it
/// across filesystems.
///
/// # Errors
///
/// [`Refusal::Outside`] for a directory outside `base`, the system's error otherwise.
pub fn place_file(
    source: &Path,
    base: &Path,
    directory: &Path,
    filename: &str,
    mode: u32,
) -> Result<String, Refusal> {
    std::fs::set_permissions(source, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    let dir_fd = open_directory_within(base, directory)?;
    // A link to a free name takes it as the exclusive create would, without replacing a file
    // (ext4 writes out the data of a file renamed over another first: 22 ms at the median here),
    // and the upload's own name is then let go. A link, unlike renameat2's no-replace flag, is
    // there on every C library the server is built against, musl's included.
    let (stem, ext) = splitext(filename);
    let mut candidate = filename.to_owned();
    let mut counter = 0;
    loop {
        match linkat(
            AT_FDCWD,
            source,
            &dir_fd,
            candidate.as_str(),
            AtFlags::empty(),
        ) {
            Ok(()) => {
                std::fs::remove_file(source)?;
                return Ok(candidate);
            }
            Err(Errno::EEXIST) => {
                counter += 1;
                candidate = format!("{stem}-{counter}{ext}");
            }
            Err(_) => break,
        }
    }
    let (out_fd, name) = create_exclusive(&dir_fd, filename, mode)?;
    if renameat(AT_FDCWD, source, &dir_fd, name.as_str()).is_err() {
        let mut from = std::fs::File::open(source)?;
        let mut to = std::fs::File::from(out_fd.try_clone()?);
        io::copy(&mut from, &mut to)?;
        fchmod(&to, Mode::from_bits_truncate(mode))?;
        std::fs::remove_file(source)?;
    }
    Ok(name)
}

/// What file work run on tokio's blocking pool returned, a panic that ended it as an I/O error.
///
/// # Errors
///
/// The work's own error, or the panic.
pub async fn joined<T>(work: tokio::task::JoinHandle<io::Result<T>>) -> io::Result<T> {
    work.await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
}

/// `shutil.rmtree(path)`, on tokio's blocking pool.
///
/// # Errors
///
/// Where the tree cannot be removed whole.
pub async fn remove_tree(path: PathBuf) -> io::Result<()> {
    joined(tokio::task::spawn_blocking(move || remove_dir_all(&path))).await
}

/// `os.makedirs(path, mode, exist_ok=True)`, on tokio's blocking pool.
///
/// # Errors
///
/// Where a directory of the path cannot be made.
pub async fn make_dirs(path: PathBuf, mode: u32) -> io::Result<()> {
    joined(tokio::task::spawn_blocking(move || {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), mode);
        builder.create(path)
    }))
    .await
}

/// An `OSError` as Python words it: `[Errno 13] Permission denied: '<path>'`.
#[must_use]
pub fn python_os_error(error: &io::Error, path: &Path) -> String {
    match error.raw_os_error() {
        Some(code) => format!(
            "[Errno {code}] {}: {}",
            Errno::from_raw(code).desc(),
            crate::users::python_repr(&path.to_string_lossy())
        ),
        None => error.to_string(),
    }
}

/// A file's status as `lstat` gives it, relative to a directory.
///
/// # Errors
///
/// The system's.
pub fn lstat_at(dir_fd: impl AsFd, name: &std::ffi::OsStr) -> io::Result<FileStat> {
    Ok(fstatat(dir_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW)?)
}

/// Whether a status is a directory's.
#[must_use]
pub fn is_dir(stat: &FileStat) -> bool {
    SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT == SFlag::S_IFDIR
}

/// Whether a status is a regular file's.
#[must_use]
pub fn is_file(stat: &FileStat) -> bool {
    SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT == SFlag::S_IFREG
}

/// The names in an open directory, `.` and `..` left out.
///
/// # Errors
///
/// The system's.
pub fn list_at(dir_fd: &OwnedFd) -> io::Result<Vec<OsString>> {
    let directory = nix::dir::Dir::from_fd(dir_fd.try_clone()?)?;
    let mut names = Vec::new();
    for entry in directory {
        let name = entry?.file_name().to_bytes().to_vec();
        if name != b"." && name != b".." {
            names.push(std::ffi::OsStr::from_bytes(&name).to_os_string());
        }
    }
    Ok(names)
}

/// `shutil.rmtree(name, dir_fd=...)`: a tree removed through descriptors, no link followed. What is
/// gone by the time it is reached is no error: a session may still be ending in it.
///
/// # Errors
///
/// The first error met, as `rmtree` raises it.
pub fn rmtree_at(dir_fd: impl AsFd, name: &std::ffi::OsStr) -> io::Result<()> {
    /// A directory being emptied: its name, which it is, and what is left of it.
    struct Level {
        name: OsString,
        id: (libc::dev_t, libc::ino_t),
        left: Vec<OsString>,
    }
    let opened = |parent: BorrowedFd<'_>, name: &std::ffi::OsStr| {
        openat(
            parent,
            name,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
    };
    let gone = |removed: nix::Result<()>| match removed {
        Err(Errno::ENOENT) => Ok(()),
        removed => removed,
    };
    let id_of = |tree: &OwnedFd| fstat(tree).map(|stat| (stat.st_dev, stat.st_ino));
    let level = |tree: &OwnedFd, name: &std::ffi::OsStr| -> io::Result<Level> {
        // A read-only directory (a Go module cache's) lets nothing go; of another user's it stays so.
        let mode = Mode::from_bits_truncate(fstat(tree)?.st_mode);
        if !mode.contains(Mode::S_IRWXU) {
            let _ = nix::sys::stat::fchmod(tree, mode | Mode::S_IRWXU);
        }
        Ok(Level {
            name: name.to_os_string(),
            id: id_of(tree)?,
            left: list_at(tree)?,
        })
    };
    // A session nests directories as deep as it likes, so the way down is kept off the thread's
    // stack, whose overflow ends the server, and only the deepest directory is kept open.
    let mut tree = opened(dir_fd.as_fd(), name)?;
    let mut levels = vec![level(&tree, name)?];
    while let Some(deepest) = levels.last_mut() {
        if let Some(entry) = deepest.left.pop() {
            let stat = match lstat_at(&tree, &entry) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                stat => stat?,
            };
            if !is_dir(&stat) {
                gone(unlinkat(
                    &tree,
                    entry.as_os_str(),
                    UnlinkatFlags::NoRemoveDir,
                ))?;
                continue;
            }
            let below = match opened(tree.as_fd(), &entry) {
                Err(Errno::ENOENT) => continue,
                below => below?,
            };
            let next = level(&below, &entry)?;
            if next.left.is_empty() {
                // From here: the way back up takes search permission, which an empty one may lack.
                gone(unlinkat(&tree, entry.as_os_str(), UnlinkatFlags::RemoveDir))?;
            } else {
                tree = below;
                levels.push(next);
            }
            continue;
        }
        let Some(Level { name, .. }) = levels.pop() else {
            break;
        };
        let Some(above) = levels.last() else {
            unlinkat(&dir_fd, name.as_os_str(), UnlinkatFlags::RemoveDir)?;
            break;
        };
        tree = opened(tree.as_fd(), std::ffi::OsStr::new(".."))?;
        if id_of(&tree)? != above.id {
            return Err(io::Error::other(
                "a directory was moved while it was removed",
            ));
        }
        unlinkat(&tree, name.as_os_str(), UnlinkatFlags::RemoveDir)?;
    }
    Ok(())
}

/// [`std::fs::remove_dir_all`] for a tree a session wrote, whatever its depth: the standard
/// library's goes down it on the thread's stack.
///
/// # Errors
///
/// The first error met.
pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_symlink() {
        return std::fs::remove_file(path);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let parent = open(
        parent,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
        Mode::empty(),
    )?;
    rmtree_at(&parent, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_resolve_as_python_resolves_them() {
        let directory = tempfile::tempdir().expect("a directory");
        let real = std::fs::canonicalize(directory.path()).expect("real");
        std::os::unix::fs::symlink(&real, real.join("link")).expect("a link");
        assert_eq!(
            realpath(&real.join("link/missing/x.yml")),
            real.join("missing/x.yml")
        );
        assert_eq!(abspath(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(safe_join(&real, &["x.yml"]), Some(real.join("x.yml")));
        assert_eq!(safe_join(&real, &["../x.yml"]), None);
        assert_eq!(safe_join(&real, &["/etc"]), None);
    }

    #[test]
    fn a_tree_with_read_only_directories_is_removed() {
        let directory = tempfile::tempdir().expect("a directory");
        let modules = directory.path().join("home/go/mod");
        std::fs::create_dir_all(modules.join("x@v1")).expect("directories");
        std::fs::write(modules.join("x@v1/x.go"), "package x").expect("a file");
        for read_only in [modules.join("x@v1"), modules] {
            std::fs::set_permissions(
                &read_only,
                std::os::unix::fs::PermissionsExt::from_mode(0o555),
            )
            .expect("read-only");
        }
        remove_dir_all(&directory.path().join("home")).expect("removed");
        assert!(!directory.path().join("home").exists());
    }

    #[test]
    fn names_split_and_normalize_as_python_does_them() {
        for (path, normal) in [
            ("", "."),
            ("/a//b/./c/..", "/a/b"),
            ("//a", "//a"),
            ("///a", "/a"),
            ("../x/../../y", "../../y"),
            ("/..", "/"),
            ("a/..", "."),
        ] {
            assert_eq!(normpath(path), normal, "{path}");
        }
        assert_eq!(splitext("a.tar.gz"), ("a.tar", ".gz"));
        assert_eq!(splitext(".bashrc"), (".bashrc", ""));
        assert_eq!(splitext("..x.y"), ("..x", ".y"));
        assert_eq!(basename("/d/f.txt"), "f.txt");
        assert_eq!(basename("d/"), "");
    }

    #[test]
    fn a_file_created_by_name_passes_over_a_planted_link() {
        let tree = tempfile::tempdir().expect("a directory");
        let (folder, outside) = (tree.path().join("files"), tree.path().join("outside"));
        std::fs::create_dir_all(&folder).expect("a folder");
        std::fs::create_dir_all(&outside).expect("a folder");
        std::os::unix::fs::symlink(outside.join("planted.txt"), folder.join("doc.txt"))
            .expect("a link");
        let dir_fd = open_directory_within(&folder, &folder).expect("opened");
        let (_, name) = create_exclusive(&dir_fd, "doc.txt", 0o644).expect("created");
        assert_eq!(name, "doc-1.txt");
        assert!(!outside.join("planted.txt").exists());
        let staged = tree.path().join("upload");
        std::fs::write(&staged, "upload").expect("staged");
        std::os::unix::fs::symlink(outside.join("planted.txt"), folder.join("x.txt"))
            .expect("a link");
        let name = place_file(&staged, &folder, &folder, "x.txt", 0o644).expect("placed");
        assert_eq!(name, "x-1.txt");
        assert_eq!(
            std::fs::read_to_string(folder.join("x-1.txt"))
                .ok()
                .as_deref(),
            Some("upload")
        );
        assert!(!outside.join("planted.txt").exists() && !staged.exists());
    }

    #[test]
    fn what_a_swapped_link_leads_to_is_refused() {
        let tree = tempfile::tempdir().expect("a directory");
        let real = std::fs::canonicalize(tree.path()).expect("real");
        let (home, other) = (real.join("alice"), real.join("bob"));
        std::fs::create_dir_all(home.join("d")).expect("a home");
        std::fs::create_dir_all(other.join("d")).expect("another");
        std::fs::write(other.join("secret.txt"), "bob's").expect("a file");
        std::fs::write(other.join("d/f.txt"), "bob's").expect("a file");
        std::os::unix::fs::symlink(other.join("secret.txt"), home.join("a.txt")).expect("a link");
        assert!(open_within(&home, &home.join("a.txt"), OFlag::O_RDONLY, 0o644).is_err());
        std::fs::rename(home.join("d"), home.join("d.aside")).expect("aside");
        std::os::unix::fs::symlink(other.join("d"), home.join("d")).expect("a link");
        assert!(matches!(
            open_within(&home, &home.join("d/f.txt"), OFlag::O_RDONLY, 0o644),
            Err(Refusal::Outside)
        ));
        assert!(open_parent_within(&home, &home.join("d/f.txt")).is_err());
        let (parent, name) = open_parent_within(&home, &home.join("d")).expect("the home");
        rmtree_at(&parent, &name).expect_err("a link is no tree to remove");
        assert!(other.join("d/f.txt").exists());
    }

    /// A chain of `depth` directories in `root`, made as a session can make one: past what a path
    /// may name.
    fn deep(root: &Path, depth: usize) {
        let mut at = OwnedFd::from(std::fs::File::open(root).expect("the root"));
        for _ in 0..depth {
            nix::sys::stat::mkdirat(&at, "d", Mode::from_bits_truncate(0o755)).expect("made");
            at = openat(
                &at,
                "d",
                OFlag::O_RDONLY | OFlag::O_DIRECTORY,
                Mode::empty(),
            )
            .expect("opened");
        }
    }

    #[test]
    fn a_tree_of_any_depth_is_removed() {
        let tree = tempfile::tempdir().expect("a directory");
        for whole in [false, true] {
            deep(tree.path(), 4_000);
            std::fs::write(tree.path().join("d/d/file"), "x").expect("a file");
            let (root, path) = (
                OwnedFd::from(std::fs::File::open(tree.path()).expect("the root")),
                tree.path().join("d"),
            );
            // An eighth of the stack of tokio's threads, for a tree an eighth as deep as one a
            // session makes; some kernels' security modules refuse a deeper one here.
            std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || {
                    if whole {
                        remove_dir_all(&path)
                    } else {
                        rmtree_at(&root, std::ffi::OsStr::new("d"))
                    }
                })
                .expect("a thread")
                .join()
                .expect("no panic")
                .expect("removed");
            assert!(!tree.path().join("d").exists());
        }
    }

    #[test]
    fn an_empty_directory_nobody_may_enter_is_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let tree = tempfile::tempdir().expect("a directory");
        let shut = tree.path().join("d/shut");
        std::fs::create_dir_all(&shut).expect("a directory");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        remove_dir_all(&tree.path().join("d")).expect("removed");
        assert!(!tree.path().join("d").exists());
    }

    #[test]
    fn a_link_is_removed_and_what_it_leads_to_kept() {
        let tree = tempfile::tempdir().expect("a directory");
        std::fs::create_dir(tree.path().join("kept")).expect("a directory");
        std::os::unix::fs::symlink("kept", tree.path().join("link")).expect("a link");
        remove_dir_all(&tree.path().join("link")).expect("removed");
        assert!(tree.path().join("kept").is_dir() && !tree.path().join("link").exists());
        assert!(remove_dir_all(&tree.path().join("gone")).is_err());
    }
}
