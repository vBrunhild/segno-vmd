use std::fmt;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Root can still change the file after the check.
#[derive(Debug)]
pub struct RootOwnedFile(PathBuf);

impl RootOwnedFile {
    pub fn resolve(path: &Path) -> Result<Self, UntrustedFile> {
        let (file, _facts) = resolve_with_facts(path)?;

        Ok(file)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[derive(Debug)]
pub struct VmReadableFile(RootOwnedFile);

impl VmReadableFile {
    pub fn resolve(path: &Path) -> Result<Self, UntrustedFile> {
        let (file, facts) = resolve_with_facts(path)?;

        judge_vm_access(facts)
            .map_err(|distrust| UntrustedFile::new(file.path(), Reason::Distrusted(distrust)))?;

        Ok(Self(file))
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

#[derive(Debug)]
pub struct FirecrackerBinary(RootOwnedFile);

impl FirecrackerBinary {
    pub fn resolve(path: &Path) -> Result<Self, UntrustedFile> {
        let file = RootOwnedFile::resolve(path)?;

        // The jailer uses the file name in the path of the jail.
        if file.path().file_name() != Some("firecracker".as_ref()) {
            return Err(UntrustedFile::new(file.path(), Reason::NotFirecracker));
        }

        Ok(Self(file))
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

fn resolve_with_facts(path: &Path) -> Result<(RootOwnedFile, FileFacts), UntrustedFile> {
    let canonical =
        fs::canonicalize(path).map_err(|error| UntrustedFile::new(path, Reason::Io(error)))?;

    let facts = FileFacts::read(&canonical)?;
    judge_file(facts)
        .map_err(|distrust| UntrustedFile::new(&canonical, Reason::Distrusted(distrust)))?;

    for parent in canonical.ancestors().skip(1) {
        judge_parent(FileFacts::read(parent)?)
            .map_err(|distrust| UntrustedFile::new(parent, Reason::Distrusted(distrust)))?;
    }

    Ok((RootOwnedFile(canonical), facts))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
enum FileKind {
    Regular,
    Directory,
    Other,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
struct FileFacts {
    owner: u32,
    mode: u32,
    kind: FileKind,
}

impl FileFacts {
    fn read(path: &Path) -> Result<Self, UntrustedFile> {
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| UntrustedFile::new(path, Reason::Io(error)))?;

        Ok(Self::from(&metadata))
    }

    const fn is_writable_by_group_or_others(self) -> bool {
        self.mode & 0o022 != 0
    }

    const fn is_sticky(self) -> bool {
        self.mode & 0o1000 != 0
    }

    const fn is_readable_by_others(self) -> bool {
        self.mode & 0o004 != 0
    }
}

impl From<&Metadata> for FileFacts {
    fn from(metadata: &Metadata) -> Self {
        let kind = if metadata.is_file() {
            FileKind::Regular
        } else if metadata.is_dir() {
            FileKind::Directory
        } else {
            FileKind::Other
        };

        Self {
            owner: metadata.uid(),
            mode: metadata.mode(),
            kind,
        }
    }
}

const fn judge_file(facts: FileFacts) -> Result<(), Distrust> {
    if !matches!(facts.kind, FileKind::Regular) {
        return Err(Distrust::NotRegularFile);
    }

    if facts.owner != 0 {
        return Err(Distrust::NotOwnedByRoot);
    }

    if facts.is_writable_by_group_or_others() {
        return Err(Distrust::WritableByGroupOrOthers);
    }

    Ok(())
}

const fn judge_parent(facts: FileFacts) -> Result<(), Distrust> {
    if !matches!(facts.kind, FileKind::Directory) {
        return Err(Distrust::NotDirectory);
    }

    if facts.owner != 0 {
        return Err(Distrust::NotOwnedByRoot);
    }

    // In a sticky directory, others cannot replace the files of root.
    if facts.is_writable_by_group_or_others() && !facts.is_sticky() {
        return Err(Distrust::WritableByGroupOrOthers);
    }

    Ok(())
}

const fn judge_vm_access(facts: FileFacts) -> Result<(), Distrust> {
    if !facts.is_readable_by_others() {
        return Err(Distrust::NotReadableByOthers);
    }

    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Distrust {
    NotRegularFile,
    NotDirectory,
    NotOwnedByRoot,
    WritableByGroupOrOthers,
    NotReadableByOthers,
}

impl fmt::Display for Distrust {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotRegularFile => "not a regular file",
            Self::NotDirectory => "not a directory",
            Self::NotOwnedByRoot => "not owned by root",
            Self::WritableByGroupOrOthers => "writable by group or others",
            Self::NotReadableByOthers => "not readable by others",
        })
    }
}

#[derive(Debug)]
pub struct UntrustedFile {
    path: PathBuf,
    reason: Reason,
}

#[derive(Debug)]
pub enum Reason {
    Io(io::Error),
    Distrusted(Distrust),
    NotFirecracker,
}

impl UntrustedFile {
    fn new(path: &Path, reason: Reason) -> Self {
        Self {
            path: path.to_path_buf(),
            reason,
        }
    }

    pub const fn reason(&self) -> &Reason {
        &self.reason
    }
}

impl fmt::Display for UntrustedFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.reason)
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Distrusted(distrust) => distrust.fmt(formatter),
            Self::NotFirecracker => formatter.write_str("the file name is not firecracker"),
        }
    }
}

/// Tests cannot create files that belong to root.
#[cfg(test)]
pub mod examples {
    use super::{FirecrackerBinary, PathBuf, RootOwnedFile, VmReadableFile};

    pub fn vm_readable_file(path: impl Into<PathBuf>) -> VmReadableFile {
        VmReadableFile(root_owned_file(path))
    }

    pub fn root_owned_file(path: impl Into<PathBuf>) -> RootOwnedFile {
        RootOwnedFile(path.into())
    }

    pub fn firecracker_binary(path: impl Into<PathBuf>) -> FirecrackerBinary {
        FirecrackerBinary(root_owned_file(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn file(owner: u32, mode: u32) -> FileFacts {
        FileFacts {
            owner,
            mode,
            kind: FileKind::Regular,
        }
    }

    const fn directory(owner: u32, mode: u32) -> FileFacts {
        FileFacts {
            owner,
            mode,
            kind: FileKind::Directory,
        }
    }

    #[test]
    fn only_root_may_change_a_file() {
        assert_eq!(judge_file(file(0, 0o444)), Ok(()));
        assert_eq!(judge_file(file(0, 0o600)), Ok(()));
        assert_eq!(judge_file(file(1000, 0o444)), Err(Distrust::NotOwnedByRoot));

        for mode in [0o464, 0o446, 0o1666] {
            assert_eq!(
                judge_file(file(0, mode)),
                Err(Distrust::WritableByGroupOrOthers)
            );
        }
    }

    #[test]
    fn a_trusted_file_is_a_regular_file() {
        let other = FileFacts {
            kind: FileKind::Other,
            ..file(0, 0o444)
        };

        assert_eq!(judge_file(other), Err(Distrust::NotRegularFile));
        assert_eq!(
            judge_file(directory(0, 0o755)),
            Err(Distrust::NotRegularFile)
        );
    }

    #[test]
    fn only_root_may_replace_entries_of_a_parent() {
        for mode in [0o755, 0o700, 0o1775, 0o1777] {
            assert_eq!(judge_parent(directory(0, mode)), Ok(()));
        }

        for mode in [0o777, 0o775] {
            assert_eq!(
                judge_parent(directory(0, mode)),
                Err(Distrust::WritableByGroupOrOthers)
            );
        }

        assert_eq!(
            judge_parent(directory(1000, 0o755)),
            Err(Distrust::NotOwnedByRoot)
        );
        assert_eq!(judge_parent(file(0, 0o755)), Err(Distrust::NotDirectory));
    }

    #[test]
    fn vm_users_need_the_read_bit_of_others() {
        assert_eq!(judge_vm_access(file(0, 0o444)), Ok(()));
        assert_eq!(
            judge_vm_access(file(0, 0o440)),
            Err(Distrust::NotReadableByOthers)
        );
    }

    #[test]
    fn a_missing_file_is_named_in_the_error() {
        let error = RootOwnedFile::resolve(Path::new("/nonexistent/kernel")).unwrap_err();

        assert!(error.to_string().starts_with("/nonexistent/kernel: "));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn only_root_can_change_an_accepted_file() {
        let facts: FileFacts = kani::any();

        if judge_file(facts).is_ok() {
            assert_eq!(facts.kind, FileKind::Regular);
            assert_eq!(facts.owner, 0);
            assert_eq!(facts.mode & 0o022, 0);
        }
    }

    #[kani::proof]
    fn only_root_can_replace_files_in_an_accepted_parent() {
        let facts: FileFacts = kani::any();

        if judge_parent(facts).is_ok() {
            assert_eq!(facts.kind, FileKind::Directory);
            assert_eq!(facts.owner, 0);
            assert!(facts.mode & 0o022 == 0 || facts.mode & 0o1000 != 0);
        }
    }

    #[kani::proof]
    fn others_can_read_an_accepted_vm_file() {
        let facts: FileFacts = kani::any();

        if judge_vm_access(facts).is_ok() {
            assert_ne!(facts.mode & 0o004, 0);
        }
    }
}
