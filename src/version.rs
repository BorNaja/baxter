//! The version to show. `build.rs` includes this file, and the crate only its tests.

/// What `git describe` said, or `package`, the version in Cargo.toml, if it said nothing.
/// Only the latter needs a `v`: a tag has its own, and the hash of a commit gets none.
pub fn shown(described: Option<&str>, package: &str) -> String {
    match described.map(str::trim) {
        Some(described) if !described.is_empty() => described.to_owned(),
        _ => format!("v{package}"),
    }
}

#[cfg(test)]
mod tests {
    use super::shown;

    #[test]
    fn what_git_says_is_kept() {
        for described in ["v0.2.0", "v0.2.0-dirty", "v0.2.0-7-g862bb94", "v0.2.0-7-g862bb94-dirty", "862bb94"] {
            assert_eq!(shown(Some(&format!("{described}\n")), "9.9.9"), described);
        }
    }

    #[test]
    fn without_git_it_is_the_version_of_the_package() {
        let package = env!("CARGO_PKG_VERSION");
        for described in [None, Some(""), Some("\n")] {
            assert_eq!(shown(described, package), format!("v{package}"));
        }
    }
}
