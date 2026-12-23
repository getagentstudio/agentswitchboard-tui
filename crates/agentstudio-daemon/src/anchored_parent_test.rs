use super::*;

#[cfg(target_vendor = "apple")]
#[test]
fn only_macos_system_aliases_are_expanded_before_opening() {
    for (alias, real) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
        let path = Path::new(alias).join("socket");
        let (dir, name) = anchored_parent(&path).unwrap();
        let actual = rustix::fs::fstat(&dir).unwrap();
        let expected = rustix::fs::stat(real).unwrap();
        assert_eq!(
            (actual.st_dev, actual.st_ino),
            (expected.st_dev, expected.st_ino)
        );
        assert_eq!(name, "socket");
    }
    assert_eq!(
        directory_for_walk(Path::new("/tmp-other")),
        Path::new("/tmp-other")
    );
}

#[test]
fn user_symlinks_stay_forbidden_under_a_system_alias() {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let link = root.path().join("alias");
    std::os::unix::fs::symlink(root.path(), &link).unwrap();
    assert!(anchored_parent(&link.join("socket")).is_err());
}
