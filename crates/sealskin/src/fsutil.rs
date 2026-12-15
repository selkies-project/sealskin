// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Paths as Python's `os.path` resolves them, for the checks the Python server makes with them.

use std::path::{Component, Path, PathBuf};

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
    }
}
