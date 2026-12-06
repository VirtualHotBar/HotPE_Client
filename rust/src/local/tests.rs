use super::*;

struct Fixture {
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        Self {
            path: directory.path().to_owned(),
            _directory: directory,
        }
    }

    fn put(&self, name: &str, text: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(parent_directory(&path)).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

#[test]
fn reuses_portable_layout_and_merges_legacy_settings() {
    let fixture = Fixture::new();
    let paths = LocalPaths::new(fixture.path.clone());
    paths.ensure_directories().unwrap();
    assert_eq!(
        paths.pe_cache,
        fixture.path.join("resources").join("files").join("pe")
    );
    let mut defaults = Config::load(&paths.config).unwrap();
    assert_eq!(defaults.settings, Settings::default());
    defaults.save(&paths.config).unwrap();
    let written_defaults = read_config(&paths.config).unwrap().unwrap().value;
    assert_eq!(written_defaults["download"]["thread"], 16);
    assert_eq!(written_defaults["setting"]["pe"]["bootWaitTime"], 3);
    assert_eq!(written_defaults["notice"]["show"], false);

    fixture.put("resources/config.json", br#"{"download":{"thread":" 64 ","future":"value"},"setting":{"pe":{"bootWaitTime":12.0},"client":{"themeMode":"dark"}},"future":{"value":true}}"#);
    let mut config = Config::load(&paths.config).unwrap();
    assert_eq!(config.settings.download_threads, 64);
    assert_eq!(config.settings.boot_wait_seconds, 12);
    assert_eq!(config.settings.theme_mode, "dark");
    config.settings.boot_wait_seconds = 20;
    config.save(&paths.config).unwrap();
    assert_eq!(
        Config::load(&paths.config)
            .unwrap()
            .settings
            .boot_wait_seconds,
        20
    );
    let written = read_config(&paths.config).unwrap().unwrap().value;
    assert_eq!(written["download"]["future"], "value");
    assert_eq!(written["future"]["value"], true);

    let invalid = b"invalid data";
    fixture.put("resources/config.json", invalid);
    assert!(Config::load(&paths.config).is_err());
    assert!(config.save(&paths.config).is_err());
    assert_eq!(fs::read(&paths.config).unwrap(), invalid);
}

#[test]
fn preserves_external_config_edits_across_repeated_saves() {
    let fixture = Fixture::new();
    let path = fixture.put(
        "resources/config.json",
        br#"{"api":{"api":"https://old.example/"},"download":{"thread":16,"former":true},"setting":{"pe":{"bootWaitTime":12},"client":{"themeMode":"light"}}}"#,
    );
    let mut config = Config::load(&path).unwrap();
    let mut externally_edited = json!({
        "api": { "api": "https://new.example/" },
        "download": { "thread": 32, "legacyExtension": "preserved" },
        "setting": { "pe": { "bootWaitTime": " 27 " } },
        "future": ["保持"],
    });
    fs::write(&path, serde_json::to_vec(&externally_edited).unwrap()).unwrap();

    config.settings.theme_mode = "dark".into();
    config.save(&path).unwrap();
    externally_edited["setting"]["client"] = json!({ "themeMode": "dark" });
    assert_eq!(
        read_config(&path).unwrap().unwrap().value,
        externally_edited
    );

    externally_edited["setting"]["client"]["themeMode"] = json!("auto");
    fs::write(&path, serde_json::to_vec(&externally_edited).unwrap()).unwrap();
    config.settings.download_threads = 64;
    config.save(&path).unwrap();
    externally_edited["download"]["thread"] = json!(64);
    assert_eq!(
        read_config(&path).unwrap().unwrap().value,
        externally_edited
    );

    let compact = serde_json::to_vec(&externally_edited).unwrap();
    fs::write(&path, &compact).unwrap();
    config.save(&path).unwrap();
    assert_eq!(fs::read(path).unwrap(), compact);
}

#[cfg(unix)]
#[test]
fn saves_through_a_link_to_a_local_config_without_detaching_it() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let original =
        b"\xef\xbb\xbf{\"setting\":{\"client\":{\"themeMode\":\"light\"}},\"future\":true}\r\n";
    let target = fixture.put("portable-resources/profiles/shared.json", original);
    let resource_directory = fixture.path.join("resources");
    symlink("portable-resources", &resource_directory).unwrap();
    let alias = resource_directory.join("config.json");
    let relative = Path::new("profiles/shared.json");
    symlink(relative, &alias).unwrap();

    let mut config = Config::load(&alias).unwrap();
    config.save(&alias).unwrap();
    assert_eq!(fs::read(&target).unwrap(), original);
    assert_eq!(fs::read_link(&alias).unwrap(), relative);

    config.settings.theme_mode = "dark".into();
    config.save(&alias).unwrap();
    assert_eq!(fs::read_link(&alias).unwrap(), relative);
    assert!(fs::read(&target).unwrap().starts_with(b"\xef\xbb\xbf"));
    assert_eq!(Config::load(&target).unwrap().settings.theme_mode, "dark");
    assert_eq!(read_config(&target).unwrap().unwrap().value["future"], true);
}

#[cfg(unix)]
#[test]
fn keeps_external_and_dangling_config_links_without_overwriting_them() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let original = br#"{"future":true}"#;
    let target = fixture.put("other/shared.json", original);
    let resources = fixture.path.join("resources");
    fs::create_dir(&resources).unwrap();
    symlink("../other", resources.join("profiles")).unwrap();
    let alias = resources.join("config.json");
    let relative = Path::new("profiles/shared.json");
    symlink(relative, &alias).unwrap();

    let mut config = Config::load(&alias).unwrap();
    config.save(&alias).unwrap();
    config.settings.theme_mode = "dark".into();
    assert!(config.save(&alias).is_err());
    assert_eq!(fs::read_link(&alias).unwrap(), relative);
    assert_eq!(fs::read(target).unwrap(), original);

    fs::remove_file(&alias).unwrap();
    symlink("missing.json", &alias).unwrap();
    assert!(config.save(&alias).is_err());
    assert_eq!(fs::read_link(alias).unwrap(), Path::new("missing.json"));
    assert!(!resources.join("missing.json").exists());
}

#[cfg(unix)]
#[test]
fn rechecks_link_destination_and_contents_before_publishing_config() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let original = br#"{"future":"original"}"#;
    let target = fixture.put("resources/shared.json", original);
    fixture.put("resources/other.json", original);
    let alias = fixture.path.join("resources/config.json");
    symlink("shared.json", &alias).unwrap();
    let expected = config_link(&alias).unwrap();
    check_config_save_target(&alias, expected.as_ref(), Some(original)).unwrap();

    fs::write(&target, br#"{"future":"external edit"}"#).unwrap();
    assert!(check_config_save_target(&alias, expected.as_ref(), Some(original)).is_err());

    fs::write(&target, original).unwrap();
    fs::remove_file(&alias).unwrap();
    symlink("other.json", &alias).unwrap();
    assert!(check_config_save_target(&alias, expected.as_ref(), Some(original)).is_err());
}

#[test]
fn keeps_utf8_bom_when_saving_portable_config() {
    let fixture = Fixture::new();
    let path = fixture.put(
        "resources/config.json",
        b"\xef\xbb\xbf{\"download\":{\"thread\":16}}",
    );
    let mut config = Config::load(&path).unwrap();
    config.settings.download_threads = 64;
    config.save(&path).unwrap();

    assert!(fs::read(&path).unwrap().starts_with(b"\xef\xbb\xbf"));
    assert_eq!(Config::load(&path).unwrap().settings.download_threads, 64);
}

#[test]
fn accepts_utf16_config_from_notepad_and_preserves_its_byte_order() {
    for little_endian in [true, false] {
        let wide = |text: &str| -> Vec<u8> {
            let bom = if little_endian {
                [0xff, 0xfe]
            } else {
                [0xfe, 0xff]
            };
            bom.into_iter()
                .chain(text.encode_utf16().flat_map(|unit| {
                    if little_endian {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    }
                }))
                .collect()
        };
        let fixture = Fixture::new();
        let path = fixture.put("resources/config.json", br#"{"download":{"thread":16}}"#);
        let mut config = Config::load(&path).unwrap();
        let mut external = json!({
            "download": { "thread": " 32 " },
            "notice": { "content": "维护中 🧰" },
            "extra": { "路径": "工具箱" },
        });
        let original = wide(&serde_json::to_string(&external).unwrap());
        fs::write(&path, &original).unwrap();

        let mut reopened = Config::load(&path).unwrap();
        assert_eq!(reopened.settings.download_threads, 32);
        assert_eq!(reopened.notice.content, "维护中 🧰");
        reopened.save(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);

        config.settings.theme_mode = "dark".into();
        config.save(&path).unwrap();
        external["setting"] = json!({ "client": { "themeMode": "dark" } });
        let updated = wide(&(serde_json::to_string_pretty(&external).unwrap() + "\n"));
        assert_eq!(fs::read(&path).unwrap(), updated);

        let malformed = [updated.as_slice(), b"\xff"].concat();
        fs::write(&path, &malformed).unwrap();
        assert!(Config::load(&path).is_err());
        assert!(config.save(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), malformed);
    }
}

fn iso(sectors: u32) -> Vec<u8> {
    let mut bytes = vec![0; SECTOR * sectors as usize];
    let primary = &mut bytes[16 * SECTOR..17 * SECTOR];
    primary[..7].copy_from_slice(b"\x01CD001\x01");
    primary[80..84].copy_from_slice(&sectors.to_le_bytes());
    primary[84..88].copy_from_slice(&sectors.to_be_bytes());
    primary[128..130].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    primary[130..132].copy_from_slice(&(SECTOR as u16).to_be_bytes());
    bytes
}

#[test]
fn chooses_newest_complete_iso_and_exports_without_changing_the_cache() {
    let fixture = Fixture::new();
    let image = iso(24);
    fixture.put("res/HotPE.251209.ISO", &image);
    let path = fixture.put("res/HotPE.260123.iSo", &image);
    let partial = fixture.put("res/HotPE.260124.ISO", &image);
    fixture.put("res/HotPE.260124.ISO.aria2", b"incomplete");
    fixture.put("res/HotPE.260125.ISO", &image[..23 * SECTOR]);
    let cached = scan_iso_cache(&fixture.path.join("res")).unwrap();
    assert_eq!(
        cached
            .iter()
            .map(|item| item.release_id)
            .collect::<Vec<_>>(),
        [260123, 251209]
    );
    assert_eq!(fs::read_dir(fixture.path.join("res")).unwrap().count(), 5);

    let destination = fixture.put("导出.iso", b"previous contents");
    export_iso(&path, &destination).unwrap();
    assert_eq!(fs::read(&destination).unwrap(), image);
    assert!(export_iso(&partial, &destination).is_err());
    assert_eq!(fs::read(&destination).unwrap(), image);
    assert!(export_iso(&path, &path).is_ok());
    assert_eq!(fs::read(path).unwrap(), image);
}

#[test]
fn scans_and_exports_a_completed_iso_without_touching_separate_staging_files() {
    let fixture = Fixture::new();
    let image = iso(24);
    let source = fixture.put("res/HotPE-V2.8.251018.iso", &image);
    let partial = fixture.put("res/HotPE-V2.8.251018.iso.part", b"older partial bytes");
    let sidecar = fixture.put("res/HotPE-V2.8.251018.iso.part.aria2", b"portable progress");

    let cached = scan_iso_cache(parent_directory(&source)).unwrap();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].path, source);
    let destination = fixture.path.join("导出.iso");
    export_iso(&source, &destination).unwrap();
    assert_eq!(fs::read(destination).unwrap(), image);
    assert_eq!(fs::read(source).unwrap(), image);
    assert_eq!(fs::read(partial).unwrap(), b"older partial bytes");
    assert_eq!(fs::read(sidecar).unwrap(), b"portable progress");
}

#[cfg(any(unix, windows))]
#[test]
fn unavailable_newer_iso_does_not_hide_an_available_legacy_image() {
    let fixture = Fixture::new();
    let older_image = iso(24);
    let older = fixture.put("resources/files/pe/HotPE.240101.ISO", &older_image);
    let unavailable = fixture.put("resources/files/pe/HotPE.251209.ISO", &iso(30));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&unavailable, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&unavailable).is_ok() {
            // A privileged process can read the fixture despite its permission bits.
            return;
        }
    }
    #[cfg(windows)]
    let _exclusive_access = {
        use std::os::windows::fs::OpenOptionsExt;

        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&unavailable)
            .unwrap()
    };

    let cached = scan_iso_cache(parent_directory(&older)).unwrap();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].path, older);
    assert_eq!(cached[0].release_id, 240101);
    assert_eq!(cached[0].size, older_image.len() as u64);

    let exported = fixture.put("exported.ISO", b"existing export");
    assert!(export_iso(&unavailable, &exported).is_err());
    assert_eq!(fs::read(&exported).unwrap(), b"existing export");
    export_iso(&cached[0].path, &exported).unwrap();
    assert_eq!(fs::read(exported).unwrap(), older_image);
}

#[cfg(unix)]
#[test]
fn scans_and_exports_a_complete_iso_at_the_filesystem_name_limit() {
    let fixture = Fixture::new();
    let image = iso(24);
    fixture.put("res/HotPE.251209.ISO", &image);
    let long_name = format!("{}.260129.iso", "x".repeat(244));
    assert_eq!(long_name.len(), 255);
    let source = fixture.put(&format!("res/{long_name}"), &image);
    assert!(valid_iso_image(&source).unwrap());

    let cached = scan_iso_cache(&fixture.path.join("res")).unwrap();
    assert_eq!(cached.len(), 2);
    assert_eq!(cached[0].file_name, long_name);

    let destination = fixture.put("导出.iso", b"previous contents");
    export_iso(&source, &destination).unwrap();
    assert_eq!(fs::read(destination).unwrap(), image);
    assert_eq!(fs::read(source).unwrap(), image);
}

#[test]
fn recognizes_udf_images_and_their_backup_anchor() {
    let fixture = Fixture::new();
    let mut image = vec![0; SECTOR * 1024];
    image[17 * SECTOR + 1..17 * SECTOR + 6].copy_from_slice(b"NSR02");
    let anchor = &mut image[1023 * SECTOR..];
    anchor[..2].copy_from_slice(&2_u16.to_le_bytes());
    anchor[12..16].copy_from_slice(&1023_u32.to_le_bytes());
    let valid = fixture.put("udf.iso", &image);
    assert!(valid_iso_image(&valid).unwrap());
    let truncated = fixture.put("partial.iso", &image[..1023 * SECTOR]);
    assert!(!valid_iso_image(&truncated).unwrap());
}

#[test]
fn recognizes_official_and_older_iso_version_names() {
    let fixture = Fixture::new();
    let image = iso(24);
    fixture.put("res/备用镜像.iso", &image);
    fixture.put("res/HotPE-V2.8.251018.iso", &image);
    fixture.put("res/HotPE-V2.6.241012.ISO", &image);
    let images = scan_iso_cache(&fixture.path.join("res")).unwrap();
    assert_eq!(
        images
            .iter()
            .map(|image| image.release_id)
            .collect::<Vec<_>>(),
        [251018, 241012, 0]
    );
    assert_eq!(release_id_from_iso_name("HotPE-V2.6.241012.ISO"), 241012);
    assert_eq!(release_id_from_iso_name("备用镜像.iso"), 0);
}

#[test]
fn saves_jpeg_wallpaper_without_overwriting_it_on_invalid_input() {
    let fixture = Fixture::new();
    let original = b"\xff\xd8\xffold";
    let settings_wallpaper = fixture.put("HotPE/wallpaper.jpg", original);
    let invalid = fixture.put("wallpaper.png", b"invalid");
    assert!(save_wallpaper(&fixture.path, &invalid).is_err());
    assert_eq!(fs::read(&settings_wallpaper).unwrap(), original);
    let selected = fixture.put("新壁纸.jpeg", b"\xff\xd8\xffselected");
    save_wallpaper(&fixture.path, &selected).unwrap();
    assert_eq!(
        wallpaper_path(&fixture.path),
        Some(settings_wallpaper.clone())
    );
    assert_eq!(
        fs::read(settings_wallpaper).unwrap(),
        fs::read(&selected).unwrap()
    );
    let download = fixture.put("导出的壁纸.jpeg", b"previous file");
    export_wallpaper(&selected, &download).unwrap();
    let downloaded = fs::read(&download).unwrap();
    assert_eq!(downloaded, fs::read(selected).unwrap());
    assert!(export_wallpaper(&invalid, &download).is_err());
    assert_eq!(fs::read(&download).unwrap(), downloaded);
}

#[test]
fn patches_ini_in_place_preserving_comments_sections_and_encoding() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path.join(LEGACY_MODULES)).unwrap();
    let expected = b"\xef\xbb\xbf;comment\r\n[Information]\r\nReleaseVersion = 250101 ; keep this\r\nInstallation_Method=\r\n[custom]\r\nvalue=\x81\xff\r\n";
    let path = fixture.put("HotPE/confi.ini", expected);
    assert_eq!(
        read_pe_install(&fixture.path).unwrap().unwrap().release_id,
        Some(250101)
    );
    write_pe_install(&fixture.path, "UDisk", 260101).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"\xef\xbb\xbf;comment\r\n[Information]\r\nReleaseVersion = 260101 ; keep this\r\nInstallation_Method=UDisk\r\n[custom]\r\nvalue=\x81\xff\r\n");

    let wide = |text: &str| -> Vec<u8> {
        [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    };
    fs::write(
        &path,
        wide("[information]\r\nReleaseVersion=1\r\n[保留]\r\n值=例"),
    )
    .unwrap();
    write_pe_install(&fixture.path, "System", 260102).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        wide(
            "[information]\r\nReleaseVersion=260102\r\nInstallation_Method=System\r\n[保留]\r\n值=例"
        )
    );
    assert_eq!(
        read_pe_install(&fixture.path)
            .unwrap()
            .unwrap()
            .method
            .as_deref(),
        Some("System")
    );
}

#[test]
fn recognizes_ini_unicode_whitespace_without_rewriting_unrelated_bytes() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path.join(LEGACY_MODULES)).unwrap();
    let section = "[information\u{00a0}]\u{3000}\r\n";
    let suffix = &b"\x81\xff\r\n[custom]\r\nReleaseVersion=unchanged\r\n"[..];
    let original = [
        section.as_bytes(),
        "\u{3000}ReleaseVersion\u{00a0}=\u{3000}251018\u{00a0}\r\n\u{feff}Installation_Method\u{3000}=\u{00a0}UDisk\u{3000};".as_bytes(),
        suffix,
    ]
    .concat();
    let path = fixture.put("HotPE/confi.ini", &original);
    let installed = read_pe_install(&fixture.path).unwrap().unwrap();
    assert_eq!(installed.release_id, Some(251018));
    assert_eq!(installed.method.as_deref(), Some("UDisk"));

    write_pe_install(&fixture.path, "System", 251209).unwrap();
    let updated = [
        section.as_bytes(),
        "\u{3000}ReleaseVersion\u{00a0}=\u{3000}251209\u{00a0}\r\n\u{feff}Installation_Method\u{3000}=\u{00a0}System\u{3000};".as_bytes(),
        suffix,
    ]
    .concat();
    assert_eq!(fs::read(path).unwrap(), updated);
}

#[test]
fn recognizes_legacy_quoted_ini_values_and_preserves_utf16() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path.join(MODULES)).unwrap();
    let wide = |text: &str| -> Vec<u8> {
        [0xfe, 0xff]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect()
    };
    let original = concat!(
        "[information]\n",
        "ReleaseVersion = '\"\\u0032\\u0035\\u0031\\u0030\\u0031\\u0038\"'\n",
        "Installation_Method = \"custom;tag#x\\\" quoted\"\n",
        "[自定义]\r\n值=保持",
    );
    let path = fixture.put("HotPE/confi.ini", &wide(original));
    let installed = read_pe_install(&fixture.path).unwrap().unwrap();
    assert_eq!(installed.release_id, Some(251018));
    assert_eq!(installed.method.as_deref(), Some("custom;tag#x\" quoted"));

    write_pe_install(&fixture.path, "UDisk", 251209).unwrap();
    assert_eq!(
        fs::read(path).unwrap(),
        wide(
            "[information]\nReleaseVersion = 251209\nInstallation_Method = UDisk\n[自定义]\r\n值=保持"
        ),
    );
}

#[test]
fn reads_and_patches_cr_only_pe_config_without_changing_line_endings() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path.join(LEGACY_MODULES)).unwrap();
    let path = fixture.put(
        "HotPE/confi.ini",
        b"[information]\rReleaseVersion=251018 ; good\r[custom]\rvalue=other\r",
    );
    let installed = read_pe_install(&fixture.path).unwrap().unwrap();
    assert_eq!(installed.release_id, Some(251018));
    assert_eq!(installed.method, None);

    write_pe_install(&fixture.path, "UDisk", 251209).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        b"[information]\rReleaseVersion=251209 ; good\rInstallation_Method=UDisk\r[custom]\rvalue=other\r"
    );
    let updated = read_pe_install(&fixture.path).unwrap().unwrap();
    assert_eq!(updated.release_id, Some(251209));
    assert_eq!(updated.method.as_deref(), Some("UDisk"));
}

#[test]
fn inserts_pe_fields_with_their_section_line_ending_in_a_mixed_file() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path.join(MODULES)).unwrap();
    let path = fixture.put(
        "HotPE/confi.ini",
        b"; header\r\n[information]\rReleaseVersion=251018\r[custom]\nvalue=other\r\n",
    );
    assert_eq!(
        read_pe_install(&fixture.path).unwrap().unwrap().release_id,
        Some(251018)
    );

    write_pe_install(&fixture.path, "System", 251209).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        b"; header\r\n[information]\rReleaseVersion=251209\rInstallation_Method=System\r[custom]\nvalue=other\r\n"
    );
}

#[test]
fn requires_a_version_marker_without_requiring_an_installation_method() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path.join(LEGACY_MODULES)).unwrap();
    let path = fixture.put("HotPE/confi.ini", b"");
    for bytes in [
        &b""[..],
        b"[settings]\nReleaseVersion=241012\n",
        b"[information\nReleaseVersion=241012\n",
        b"[information]\nInstallation_Method=UDisk\n",
        b"[information]\nReleaseVersion=corrupt\n",
        b"[information]\nReleaseVersion=241012.9\n",
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(read_pe_install(&fixture.path).unwrap().is_none());
    }
    fs::write(&path, b"[Information]\nReleaseVersion=0\n").unwrap();
    let recognized = read_pe_install(&fixture.path).unwrap().unwrap();
    assert_eq!(recognized.release_id, Some(0));
    assert_eq!(recognized.method, None);

    fs::write(
        &path,
        b"[information]\nReleaseVersion=\" 241012.0 \"\nInstallation_Method=Historical\n",
    )
    .unwrap();
    let recognized = read_pe_install(&fixture.path).unwrap().unwrap();
    assert_eq!(recognized.release_id, Some(241012));
    assert_eq!(recognized.method.as_deref(), Some("Historical"));
}

#[cfg(unix)]
#[test]
fn discovers_only_installs_with_unlinked_markers_on_the_selected_volume() {
    use std::os::unix::fs::symlink;

    let external = Fixture::new();
    let external_marker =
        external.put("HotPE/confi.ini", b"[information]\nReleaseVersion=251209\n");
    let external_modules = external.path.join(MODULES);
    fs::create_dir(&external_modules).unwrap();

    let linked_marker = Fixture::new();
    fs::create_dir(linked_marker.path.join(MODULES)).unwrap();
    fs::create_dir(linked_marker.path.join("HotPE")).unwrap();
    symlink(&external_marker, linked_marker.path.join("HotPE/confi.ini")).unwrap();
    assert!(read_pe_install(&linked_marker.path).unwrap().is_none());

    let linked_directory = Fixture::new();
    fs::create_dir(linked_directory.path.join(MODULES)).unwrap();
    symlink(
        external.path.join("HotPE"),
        linked_directory.path.join("HotPE"),
    )
    .unwrap();
    assert!(read_pe_install(&linked_directory.path).unwrap().is_none());

    let linked_modules = Fixture::new();
    linked_modules.put("HotPE/confi.ini", b"[information]\nReleaseVersion=251209\n");
    symlink(&external_modules, linked_modules.path.join(MODULES)).unwrap();
    assert!(read_pe_install(&linked_modules.path).unwrap().is_none());
}

#[test]
fn supports_module_states_legacy_layout_and_safe_migration_retries() {
    let fixture = Fixture::new();
    fixture.put("HotProgMods/工具_作者_1.0_说明.HPM", b"enabled");
    fixture.put("HotProgMods/关闭_作者_2_说明.hpm.off", b"disabled");
    fixture.put("HotProgMods/pending.hpm", b"partial");
    fixture.put("HotProgMods/pending.hpm.aria2", b"sidecar");
    fixture.put("HotPEModule/旧版模块.HPM", b"legacy");
    let nested = fixture.put("HotPEModule/owned/note.txt", b"unrelated");
    let original = list_hpm(&fixture.path).unwrap();
    assert_eq!(original.len(), 3);
    assert!(
        original
            .iter()
            .any(|item| item.name == "工具" && item.version == "1.0" && item.enabled)
    );
    assert!(
        original
            .iter()
            .any(|item| item.name == "关闭" && !item.enabled)
    );
    assert_eq!(migrate_hpm(&fixture.path).unwrap(), 1);
    assert_eq!(migrate_hpm(&fixture.path).unwrap(), 0);
    assert!(nested.is_file());
    assert_eq!(
        fs::read(fixture.path.join("HotProgMods/旧版模块.HPM")).unwrap(),
        b"legacy"
    );
    set_hpm_enabled(&fixture.path, "工具_作者_1.0_说明.hpm", false, false).unwrap();
    assert!(
        !list_hpm(&fixture.path)
            .unwrap()
            .into_iter()
            .find(|module| module.name == "工具")
            .unwrap()
            .enabled
    );
    set_hpm_enabled(&fixture.path, "工具_作者_1.0_说明.hpm.off", false, true).unwrap();
    delete_hpm(&fixture.path, "工具_作者_1.0_说明.HPM", false).unwrap();

    fixture.put("HotPEModule/碰撞.HPM", b"legacy bytes");
    fixture.put("HotProgMods/碰撞.hpm", b"new bytes");
    assert!(migrate_hpm(&fixture.path).is_err());
    assert_eq!(
        fs::read(fixture.path.join("HotPEModule/碰撞.HPM")).unwrap(),
        b"legacy bytes"
    );
    assert_eq!(
        fs::read(fixture.path.join("HotProgMods/碰撞.hpm")).unwrap(),
        b"new bytes"
    );
}

#[test]
fn shows_module_names_and_preinstall_metadata_like_the_legacy_manager() {
    let fixture = Fixture::new();
    let samples = [
        ("7-Zip.HPM", "7-Zip.HPM", "获取失败", "获取失败", false),
        (
            "Everything.HPM.OFF",
            "Everything.HPM.OFF",
            "获取失败",
            "获取失败",
            false,
        ),
        (
            "AIDA64_VirtualHotBar_6.33.5700_全能的硬件检测工具.HPM",
            "AIDA64",
            "6.33.5700",
            "全能的硬件检测工具",
            false,
        ),
        (
            "工具箱_作者_1.0_组件 v1.2 [PreInstall].HPM",
            "工具箱",
            "1.0",
            "组件 v1",
            false,
        ),
        (
            "启动器_作者_1.0_[PreInstall]组件 v1.2.HPM.OFF",
            "启动器",
            "1.0",
            "[PreInstall]组件 v1",
            true,
        ),
    ];
    for (file_name, ..) in samples {
        fixture.put(&format!("HotProgMods/{file_name}"), b"module fixture");
    }

    let modules = list_hpm(&fixture.path).unwrap();
    for (file_name, name, version, description, preinstall) in samples {
        let module = modules
            .iter()
            .find(|item| item.file_name == file_name)
            .unwrap();
        assert_eq!(module.name, name);
        assert_eq!(module.version, version);
        assert_eq!(module.description, description);
        assert_eq!(module.description.contains("[PreInstall]"), preinstall);
    }
}

#[test]
fn rejects_windows_path_and_device_names_on_all_hosts() {
    for name in [
        "../module.hpm",
        "..\\x.hpm",
        "C:module.hpm",
        "x.hpm:stream",
        "CON.hpm",
        "LPT².HPM",
        "x.hpm ",
        "x.hpm.",
    ] {
        assert!(validate_basename(name).is_err(), "{name}");
    }
    assert!(validate_basename("中文 模块.HPM").is_ok());
}

#[test]
fn module_destination_uses_a_read_only_preflight_and_creates_only_on_publish() {
    let fixture = Fixture::new();
    let name = "文件.HPM";
    let expected = fixture.path.join(MODULES).join(name);
    assert_eq!(hpm_download_path(&fixture.path, name).unwrap(), expected);
    assert!(!fixture.path.join(MODULES).exists());
    assert_eq!(
        ensure_hpm_download_path(&fixture.path, name).unwrap(),
        expected
    );
    assert!(fixture.path.join(MODULES).is_dir());
    fs::write(expected, b"existing").unwrap();
    assert!(ensure_hpm_download_path(&fixture.path, "文件.hpm").is_err());
}

#[test]
fn publishing_does_not_create_a_second_copy_of_a_disabled_module() {
    let fixture = Fixture::new();
    fixture.put("HotPEModule/文件.HPM.OFF", b"legacy disabled");
    assert!(ensure_hpm_download_path(&fixture.path, "文件.hpm").is_err());
    assert!(!fixture.path.join(MODULES).exists());

    fixture.put("HotProgMods/同名.HPM.OFF", b"disabled");
    assert!(ensure_hpm_download_path(&fixture.path, "同名.hpm").is_err());
    assert_eq!(list_hpm(&fixture.path).unwrap().len(), 2);
}

#[test]
fn migration_keeps_source_if_the_matching_destination_is_a_download() {
    let fixture = Fixture::new();
    let source = fixture.put("HotPEModule/模块.HPM", b"same bytes");
    let target = fixture.put("HotProgMods/模块.hpm", b"same bytes");
    let sidecar = fixture.put("HotProgMods/模块.hpm.aria2", b"part");
    assert!(migrate_hpm(&fixture.path).is_err());
    assert!(source.is_file() && target.is_file() && sidecar.is_file());
    assert_eq!(list_hpm(&fixture.path).unwrap().len(), 1);
}

#[test]
fn migration_keeps_complete_legacy_module_when_only_a_resume_sidecar_exists() {
    for suffix in [".aria2", ".part"] {
        let fixture = Fixture::new();
        let source = fixture.put("HotPEModule/Example.HPM", b"complete legacy module");
        let target = fixture.path.join("HotProgMods/Example.HPM");
        let sidecar = fixture.put(&format!("HotProgMods/Example.HPM{suffix}"), b"resume bytes");

        assert!(migrate_hpm(&fixture.path).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"complete legacy module");
        assert_eq!(fs::read(&sidecar).unwrap(), b"resume bytes");
        assert!(!target.exists());
        assert_eq!(list_hpm(&fixture.path).unwrap()[0].path, source);

        fs::remove_file(sidecar).unwrap();
        assert_eq!(migrate_hpm(&fixture.path).unwrap(), 1);
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"complete legacy module");
        assert_eq!(list_hpm(&fixture.path).unwrap()[0].path, target);
    }
}

#[test]
fn enabling_a_complete_module_does_not_attach_a_resume_sidecar() {
    let fixture = Fixture::new();
    let disabled = fixture.put("HotProgMods/Example.HPM.OFF", b"complete module");
    let sidecar = fixture.put("HotProgMods/Example.HPM.aria2", b"resume bytes");
    let active = fixture.path.join("HotProgMods/Example.HPM");

    assert!(set_hpm_enabled(&fixture.path, "Example.HPM.OFF", false, true).is_err());
    assert_eq!(fs::read(&disabled).unwrap(), b"complete module");
    assert_eq!(fs::read(&sidecar).unwrap(), b"resume bytes");
    assert!(!active.exists());
    assert_eq!(list_hpm(&fixture.path).unwrap()[0].path, disabled);

    fs::remove_file(sidecar).unwrap();
    set_hpm_enabled(&fixture.path, "Example.HPM.OFF", false, true).unwrap();
    assert_eq!(fs::read(&active).unwrap(), b"complete module");
    assert_eq!(list_hpm(&fixture.path).unwrap()[0].path, active);
}

#[test]
fn ordinary_publish_reserves_no_target_while_a_resume_sidecar_exists() {
    let fixture = Fixture::new();
    let sidecar = fixture.put("HotProgMods/Example.HPM.part", b"resume data");
    let path = hpm_download_path(&fixture.path, "Example.HPM").unwrap();

    assert!(ensure_hpm_download_path(&fixture.path, "Example.HPM").is_err());
    assert!(!path.exists());
    assert_eq!(fs::read(&sidecar).unwrap(), b"resume data");

    fs::remove_file(sidecar).unwrap();
    assert_eq!(
        ensure_hpm_download_path(&fixture.path, "Example.HPM").unwrap(),
        path
    );
}

#[test]
fn migration_preserves_the_current_state_of_an_identical_legacy_module() {
    let fixture = Fixture::new();
    let source = fixture.put("HotPEModule/Example.HPM", b"same module bytes");
    let disabled = fixture.put("HotProgMods/example.hpm.OFF", b"same module bytes");

    assert_eq!(migrate_hpm(&fixture.path).unwrap(), 1);
    let modules = list_hpm(&fixture.path).unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].path, disabled);
    assert!(!modules[0].enabled);
    assert!(!source.exists());
    assert_eq!(fs::read(disabled).unwrap(), b"same module bytes");
}

#[test]
fn migration_keeps_the_original_modified_time_of_modules() {
    use std::time::{Duration, UNIX_EPOCH};

    let fixture = Fixture::new();
    let new = fixture.put("HotPEModule/Example.HPM.OFF", b"original module");
    let duplicate = fixture.put("HotPEModule/Other.HPM", b"duplicate module");
    let existing = fixture.put("HotProgMods/other.hpm", b"duplicate module");
    let set_modified = |path: &Path, seconds| {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)))
            .unwrap();
        fs::metadata(path).unwrap().modified().unwrap()
    };
    let original_time = set_modified(&new, 1_620_000_000);
    set_modified(&duplicate, 1_650_000_000);
    let existing_time = set_modified(&existing, 1_700_000_000);

    assert_eq!(migrate_hpm(&fixture.path).unwrap(), 2);
    let migrated = fixture.path.join("HotProgMods/Example.HPM.OFF");
    assert_eq!(
        fs::metadata(&migrated).unwrap().modified().unwrap(),
        original_time
    );
    assert_eq!(fs::read(migrated).unwrap(), b"original module");
    assert_eq!(
        fs::metadata(existing).unwrap().modified().unwrap(),
        existing_time
    );
}

#[test]
fn migration_keeps_both_module_files_when_the_opposite_state_differs() {
    let fixture = Fixture::new();
    let source = fixture.put("HotPEModule/Example.HPM.OFF", b"legacy module bytes");
    let enabled = fixture.put("HotProgMods/example.hpm", b"current module bytes");

    assert!(migrate_hpm(&fixture.path).is_err());
    assert_eq!(fs::read(source).unwrap(), b"legacy module bytes");
    assert_eq!(fs::read(enabled).unwrap(), b"current module bytes");
    assert!(!fixture.path.join("HotProgMods/Example.HPM.OFF").exists());
}

#[test]
fn migration_does_not_discard_an_old_state_when_current_directory_had_no_copy() {
    let fixture = Fixture::new();
    fixture.put("HotPEModule/Example.HPM", b"same module bytes");
    fixture.put("HotPEModule/Example.HPM.off", b"same module bytes");

    assert_eq!(migrate_hpm(&fixture.path).unwrap(), 2);
    let modules = list_hpm(&fixture.path).unwrap();
    assert_eq!(modules.len(), 2);
    assert!(modules.iter().any(|module| module.enabled));
    assert!(modules.iter().any(|module| !module.enabled));
}

#[test]
fn toggling_current_module_does_not_reveal_its_legacy_copy() {
    let fixture = Fixture::new();
    let current = fixture.put("HotProgMods/Example.HPM", b"module bytes");
    let old = fixture.put("HotPEModule/example.hpm", b"module bytes");
    let unrelated = fixture.put("HotPEModule/Unrelated.HPM", b"older separate module");

    assert_eq!(list_hpm(&fixture.path).unwrap().len(), 2);
    set_hpm_enabled(&fixture.path, "EXAMPLE.hpm", false, false).unwrap();
    let disabled = current.with_file_name("Example.HPM.off");
    let modules = list_hpm(&fixture.path).unwrap();
    assert_eq!(modules.len(), 2);
    assert!(
        modules
            .iter()
            .any(|module| module.path == disabled && !module.enabled && !module.legacy)
    );
    assert!(
        modules
            .iter()
            .any(|module| module.path == unrelated && module.enabled && module.legacy)
    );
    assert_eq!(fs::read(&old).unwrap(), b"module bytes");
    assert_eq!(fs::read(disabled).unwrap(), b"module bytes");

    set_hpm_enabled(&fixture.path, "example.hpm.OFF", false, true).unwrap();
    let modules = list_hpm(&fixture.path).unwrap();
    assert_eq!(modules.len(), 2);
    assert!(
        modules
            .iter()
            .any(|module| module.path == current && module.enabled && !module.legacy)
    );
    assert_eq!(fs::read(&old).unwrap(), b"module bytes");
    assert_eq!(fs::read(current).unwrap(), b"module bytes");
}

#[test]
fn incomplete_current_module_keeps_the_legacy_copy_available() {
    let fixture = Fixture::new();
    fixture.put("HotProgMods/Example.HPM", b"partial");
    fixture.put("HotProgMods/Example.HPM.aria2", b"resume data");
    let old = fixture.put("HotPEModule/example.hpm", b"complete bytes");

    let modules = list_hpm(&fixture.path).unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].path, old);
    assert!(modules[0].enabled && modules[0].legacy);
}

#[test]
fn stale_hpm_actions_cannot_change_modules_in_another_directory() {
    let fixture = Fixture::new();
    let current = fixture.put("HotProgMods/Example.HPM", b"current module");
    let legacy = fixture.put("HotPEModule/example.hpm", b"different legacy module");
    let selected = list_hpm(&fixture.path).unwrap().remove(0);
    assert_eq!(selected.path, current);

    fs::remove_file(&current).unwrap();
    assert!(delete_hpm(&fixture.path, &selected.file_name, selected.legacy).is_err());
    assert!(set_hpm_enabled(&fixture.path, &selected.file_name, selected.legacy, false).is_err());
    assert_eq!(fs::read(&legacy).unwrap(), b"different legacy module");

    let selected_legacy = list_hpm(&fixture.path).unwrap().remove(0);
    assert_eq!(selected_legacy.path, legacy);
    fs::write(&current, b"replacement in current directory").unwrap();
    assert!(
        delete_hpm(
            &fixture.path,
            &selected_legacy.file_name,
            selected_legacy.legacy
        )
        .is_err()
    );
    assert!(
        set_hpm_enabled(
            &fixture.path,
            &selected_legacy.file_name,
            selected_legacy.legacy,
            false
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&current).unwrap(),
        b"replacement in current directory"
    );

    let selected_current = list_hpm(&fixture.path).unwrap().remove(0);
    assert_eq!(selected_current.path, current);
    delete_hpm(
        &fixture.path,
        &selected_current.file_name,
        selected_current.legacy,
    )
    .unwrap();
    assert!(!current.exists());
    assert_eq!(fs::read(&legacy).unwrap(), b"different legacy module");
    let current_fallback = list_hpm(&fixture.path).unwrap().remove(0);
    delete_hpm(
        &fixture.path,
        &current_fallback.file_name,
        current_fallback.legacy,
    )
    .unwrap();
    assert!(!legacy.exists());
}

#[cfg(unix)]
#[test]
fn legacy_migration_keeps_module_names_that_cannot_be_displayed_losslessly() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new();
    let legacy = fixture.path.join(LEGACY_MODULES);
    fs::create_dir(&legacy).unwrap();
    let raw = legacy.join(OsStr::from_bytes(b"raw-\xff.HPM"));
    fs::write(&raw, b"original bytes").unwrap();
    assert!(list_hpm(&fixture.path).unwrap().is_empty());
    assert_eq!(migrate_hpm(&fixture.path).unwrap(), 0);
    assert_eq!(fs::read(raw).unwrap(), b"original bytes");
    assert_eq!(fs::read_dir(fixture.path.join(MODULES)).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn enabling_and_disabling_keeps_user_module_attributes() {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
    };

    let fixture = Fixture::new();
    let enabled = fixture.put("HotProgMods/用户.HPM", b"original bytes");
    let attributes = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
    let encoded = enabled
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    assert_ne!(
        unsafe { SetFileAttributesW(encoded.as_ptr(), attributes) },
        0
    );
    set_hpm_enabled(&fixture.path, "用户.HPM", false, false).unwrap();
    let disabled = fixture.path.join(MODULES).join("用户.HPM.off");
    assert_eq!(
        fs::metadata(&disabled).unwrap().file_attributes() & attributes,
        attributes
    );
    set_hpm_enabled(&fixture.path, "用户.HPM.off", false, true).unwrap();
    assert_eq!(
        fs::metadata(&enabled).unwrap().file_attributes() & attributes,
        attributes
    );
    assert_eq!(fs::read(enabled).unwrap(), b"original bytes");
}

#[cfg(unix)]
#[test]
fn ignores_links_in_module_scans_and_rejects_linked_download_directories() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let unrelated = fixture.put("related-data.HPM", b"contents");
    fs::create_dir(fixture.path.join(MODULES)).unwrap();
    symlink(&unrelated, fixture.path.join(MODULES).join("link.HPM")).unwrap();
    assert!(list_hpm(&fixture.path).unwrap().is_empty());
    assert!(delete_hpm(&fixture.path, "link.HPM", false).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), b"contents");
    let linked_root = Fixture::new();
    symlink(fixture.path.join(MODULES), linked_root.path.join(MODULES)).unwrap();
    assert!(hpm_download_path(&linked_root.path, "test.HPM").is_err());
}
