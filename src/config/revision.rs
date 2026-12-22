use std::path::{Path, PathBuf};
use std::process::Command;

pub const SOURCES: [&str; 5] = [
    "build.rs",
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain.toml",
    "src",
];

pub fn read(root: &Path) -> Option<String> {
    let top = PathBuf::from(git(root, &["rev-parse", "--show-toplevel"])?);
    if top.canonicalize().ok()? != root.canonicalize().ok()? {
        return None;
    }
    let commit = git(root, &["rev-parse", "--short=7", "HEAD"])?;
    let mut status = vec!["status", "--porcelain", "--untracked-files=no", "--"];
    status.extend(SOURCES);
    if git(root, &status)?.is_empty() {
        Some(commit)
    } else {
        Some(format!("{commit}-modified"))
    }
}

pub fn history(root: &Path) -> Vec<PathBuf> {
    ["HEAD", "logs/HEAD"]
        .into_iter()
        .filter_map(|name| git(root, &["rev-parse", "--git-path", name]))
        .map(|path| root.join(path))
        .filter(|path| path.exists())
        .collect()
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> TestResult<Self> {
            let mut nonce = [0u8; 8];
            crate::auth::fill_random_bytes(&mut nonce)?;
            let name = format!("playdqmj1-revision-{:016x}", u64::from_le_bytes(nonce));
            let folder = std::env::temp_dir().join(name);
            std::fs::create_dir_all(folder.join("src"))?;
            Ok(Self(folder))
        }

        fn write(&self, path: &str, text: &str) -> TestResult {
            Ok(std::fs::write(self.0.join(path), text)?)
        }

        fn git(&self, args: &[&str]) -> TestResult {
            let identity = ["-c", "user.name=Test", "-c", "user.email=test@localhost"];
            let settings = ["-c", "commit.gpgsign=false", "-c", "core.hooksPath=none"];
            let done = Command::new("git")
                .current_dir(&self.0)
                .args(identity)
                .args(settings)
                .args(args)
                .output()?;
            if done.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&done.stderr).into())
            }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            if let Err(err) = std::fs::remove_dir_all(&self.0) {
                eprintln!("temporary repository left behind: {err}");
            }
        }
    }

    #[test]
    fn a_revision_names_this_repository_only_and_tells_a_modified_tree() -> TestResult {
        let folder = Folder::new()?;
        assert_eq!(read(&folder.0), None);
        folder.write("src/main.rs", "fn main() {}")?;
        folder.git(&["init", "--quiet"])?;
        assert_eq!(read(&folder.0), None);
        folder.git(&["add", "."])?;
        folder.git(&["commit", "--quiet", "--message", "first"])?;
        let commit = read(&folder.0).ok_or("revision")?;
        assert!(commit.len() >= 7 && commit.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(history(&folder.0).len(), 2);
        assert_eq!(read(&folder.0.join("src")), None);
        folder.write("notes.txt", "outside the build")?;
        assert_eq!(read(&folder.0).as_ref(), Some(&commit));
        folder.write("src/main.rs", "fn main() { loop {} }")?;
        assert_eq!(read(&folder.0), Some(format!("{commit}-modified")));
        Ok(())
    }
}
