use super::*;

#[test]
fn files_with_the_same_stem_do_not_get_in_each_others_way() {
    let dir = TempDir::new("disk");
    write_private(&dir.join("application.tmp"), b"tmp").unwrap();
    write_private(&dir.join("application.yml"), b"yml").unwrap();
    write_private(&dir.join("application.properties"), b"properties").unwrap();
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(
        (read("application.tmp"), read("application.yml"), read("application.properties")),
        ("tmp".into(), "yml".into(), "properties".into())
    );
    assert_eq!(dir.read_dir().unwrap().count(), 3);
}

#[test]
fn short_paths_start_at_home() {
    let home = Path::new("/home/you");
    assert_eq!(short_path(Path::new("/home/you/.config/ocdeck/local/app/files"), Some(home)), "~/.config/ocdeck/local/app/files");
    assert_eq!(short_path(Path::new("/home/you"), Some(home)), "~");
    assert_eq!(short_path(Path::new("/home/youx/files"), Some(home)), "/home/youx/files");
    assert_eq!(short_path(Path::new("/srv/files"), None), "/srv/files");
}
