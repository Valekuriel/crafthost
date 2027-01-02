from pathlib import Path
p = Path('src/software.rs')
s = p.read_text(encoding='utf-8')
marker = '\n    #[test]\n    fn prepare_stages_a_proxy'
idx = s.find(marker)
assert idx > 0
tests = r'''
    #[test]
    fn pumpkin_tag_supplies_the_minecraft_version() {
        assert_eq!(
            pumpkin_game_from_tag("0.3.1+26.4.1-26.70"),
            Some("26.4.1".to_string())
        );
        assert_eq!(pumpkin_game_from_tag("1.21.4"), Some("1.21.4".to_string()));
        assert_eq!(pumpkin_game_from_tag(""), None);
        assert_eq!(pumpkin_game_from_tag("+"), None);
    }

    #[test]
    fn pumpkin_config_uses_the_shared_log_path_and_port() {
        let text = pumpkin_config_text(25599, "A \"quoted\" MOTD", 12, "myworld");
        assert!(text.contains("default_level_name = \"myworld\""));
        assert!(text.contains("address = \"0.0.0.0:25599\""));
        assert!(text.contains("max_players = 12"));
        assert!(text.contains("motd = \"A \\\"quoted\\\" MOTD\""));
        assert!(text.contains("file = \"latest.log\""));
        assert!(!text.contains("[server]"));
    }

    #[test]
    fn configured_port_reads_pumpkin_toml_and_falls_back_to_server_properties() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-port-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("pumpkin.toml"),
            pumpkin_config_text(25588, "Test", 20, "world"),
        )
        .unwrap();
        assert_eq!(configured_port(&root, minecraft::SOFTWARE_PUMPKIN), 25588);
        fs::write(root.join("server.properties"), "server-port=25577\n").unwrap();
        assert_eq!(configured_port(&root, minecraft::SOFTWARE_PAPER), 25577);
        let _ = fs::remove_dir_all(&root);
    }

'''
s = s[:idx] + tests + s[idx:]
p.write_text(s, encoding='utf-8')

p = Path('tests/content_packages.rs')
s = p.read_text(encoding='utf-8')
s = s.replace('assert_eq!(parsed.content.loaders.len(), 14);', 'assert_eq!(parsed.content.loaders.len(), 16);')
p.write_text(s, encoding='utf-8')
print('tests ok')
