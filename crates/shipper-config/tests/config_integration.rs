use std::path::Path;

use shipper_types::{PublishPolicy, webhook::WebhookType};
use tempfile::tempdir;

use shipper_config::ShipperConfig;

#[test]
fn init_preserves_defaults_and_supports_opt_in_settings() {
    let template = ShipperConfig::default_toml_template();
    let default: ShipperConfig = toml::from_str(&template).expect("generated defaults");
    assert_eq!(
        toml::to_string(&default).unwrap(),
        toml::to_string(&ShipperConfig::default()).unwrap()
    );

    // Uncomment the optional tables as a user would. Leave guidance (##) alone.
    let example = template
        .lines()
        .skip_while(|line| *line != "# [registry]")
        .map(|line| line.strip_prefix("# ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let mut example: toml::Table = toml::from_str(&example).expect("optional TOML");
    assert_eq!(example["registry"]["name"].as_str(), Some("crates-io"));
    assert_eq!(example["rehearsal"]["enabled"].as_bool(), Some(false));
    example["rehearsal"]["enabled"] = true.into();
    // Parsing alone misses silently ignored webhook settings.
    let settings = example["webhook"].as_table_mut().unwrap();
    assert_eq!(settings.len(), 3);
    assert_eq!(settings["url"].as_str(), Some(""));
    assert_eq!(settings["webhook_type"].as_str(), Some("Generic"));
    assert_eq!(settings["timeout_secs"].as_integer(), Some(30));
    settings["url"] = "https://hooks.example.test/publish".into();
    settings["webhook_type"] = "Slack".into();
    settings["timeout_secs"] = 7.into();
    let config: ShipperConfig = example.try_into().expect("decode edited settings");
    config.validate().expect("valid optional settings");
    assert!(config.registries.find_by_name("staging").is_some());
    let runtime = config.build_runtime_options(Default::default());
    assert_eq!(runtime.rehearsal_registry.as_deref(), Some("staging"));
    assert_eq!(runtime.webhook.url, "https://hooks.example.test/publish");
    assert_eq!(runtime.webhook.webhook_type, WebhookType::Slack);
    assert_eq!(runtime.webhook.timeout_secs, 7);
}

#[test]
fn default_toml_template_is_loadable_via_file_api() {
    let td = tempdir().expect("tempdir");
    let path = td.path().join(".shipper.toml");

    std::fs::write(&path, ShipperConfig::default_toml_template()).expect("write config template");

    let loaded = ShipperConfig::load_from_file(Path::new(&path)).expect("load template");
    assert_eq!(loaded.retry.max_attempts, 6);
    assert_eq!(loaded.output.lines, 50);
    assert_eq!(loaded.policy.mode, PublishPolicy::Safe);
}

#[test]
#[serial_test::serial]
fn parse_errors_locate_the_problem_without_echoing_settings() {
    let td = tempdir().unwrap();
    let path = td.path().join(".shipper.toml");
    for (source, location, hint) in [
        (
            "# private\r\n[webhook]\r\nurl = \"https://example.org/PRIVATE_URL\r\n",
            "line 3, column 39",
            "closing",
        ),
        (
            "[webhook]\nurl = \"\"\nwebhook_type = \"PRIVATE_CHOICE\"\n",
            "line 3, column 16",
            "spelling",
        ),
        (
            "webhook = { url = \"🌐\", timeout_secs = \"PRIVATE_TIMEOUT\" }",
            "line 1, column 39",
            "integer",
        ),
        (
            "[retry]\nbase_delay = \"2PRIVATE_UNIT\"\n",
            "line 2, column 14",
            "duration",
        ),
        (
            "[flags]\nallow_dirty = \"PRIVATE_FLAG\"\n",
            "line 2, column 15",
            "true or false",
        ),
    ] {
        std::fs::write(&path, source).unwrap();
        for load in [
            ShipperConfig::load_from_file,
            ShipperConfig::load_from_file_for_diagnostics,
            ShipperConfig::load_from_file_without_value_validation,
        ] {
            let error = load(&path).expect_err("must reject invalid TOML");
            let report = format!("{error:#}");
            assert!(report.contains(".shipper.toml"));
            for rendered in [
                report.clone(),
                format!("{error:?}"),
                format!("{error:#?}"),
                error.root_cause().to_string(),
            ] {
                assert!(!rendered.contains("PRIVATE_"));
            }
            assert!(error.downcast_ref::<toml::de::Error>().is_none());
            assert!(report.contains(location), "{report}");
            assert!(report.contains(hint), "{report}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
}

#[test]
fn build_runtime_options_can_merge_cli_and_file_defaults_without_panic() {
    let config = ShipperConfig::default();
    let overrides = shipper_config::CliOverrides {
        output_lines: Some(99),
        ..Default::default()
    };

    let options = config.build_runtime_options(overrides);
    assert_eq!(options.output_lines, 99);
    assert!(!options.no_verify);
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn workspace_loaders_follow_valid_links_and_reject_dangling_links() {
    use std::os::unix::fs::symlink;

    let td = tempdir().unwrap();
    let root = td.path();
    let link = root.join(".shipper.toml");
    let loaders = [
        ShipperConfig::load_from_workspace,
        ShipperConfig::load_from_workspace_for_diagnostics,
        ShipperConfig::load_from_workspace_without_value_validation,
    ];
    for load in loaders {
        assert!(load(root).unwrap().is_none());
    }

    symlink("settings.toml", &link).unwrap();
    for load in loaders {
        let error = load(root).unwrap_err();
        assert!(format!("{error:#}").contains(".shipper.toml"));
    }
    std::fs::write(root.join("settings.toml"), "[output]\nlines = 19\n").unwrap();
    for load in loaders {
        assert_eq!(load(root).unwrap().unwrap().output.lines, 19);
        // A regular file in place of the root prevents even inspecting the entry.
        let error = load(&root.join("settings.toml")).unwrap_err();
        assert!(format!("{error:#}").contains("Failed to inspect config file"));
    }
    std::fs::write(root.join("settings.toml"), "[output]\nlines = 0\n").unwrap();
    assert!(ShipperConfig::load_from_workspace(root).is_err());
    for load in &loaders[1..] {
        assert_eq!(load(root).unwrap().unwrap().output.lines, 0);
    }
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        Path::new("settings.toml")
    );
}

#[test]
#[serial_test::serial]
fn jitter_settings_require_finite_fractions_at_the_validation_boundary() {
    let td = tempdir().unwrap();
    let path = td.path().join(".shipper.toml");
    for (table, key) in [("retry", "jitter"), ("readiness", "jitter_factor")] {
        for value in ["nan", "+nan", "-nan", "inf", "-inf", "-0.01", "1.01"] {
            std::fs::write(&path, format!("[{table}]\n{key} = {value}\n")).unwrap();
            // Diagnostic loading can still inspect values before validation.
            let config = ShipperConfig::load_from_file_for_diagnostics(&path).unwrap();
            let message = format!("{table}.{key} must be between 0.0 and 1.0");
            assert_eq!(config.validate().unwrap_err().to_string(), message);
            let error = ShipperConfig::load_from_file(&path).unwrap_err();
            assert!(
                format!("{error:#}").contains(&message),
                "{value}: {error:#}"
            );
        }
        for value in ["0.0", "0.5", "1.0"] {
            std::fs::write(&path, format!("[{table}]\n{key} = {value}\n")).unwrap();
            ShipperConfig::load_from_file(&path).expect("inclusive jitter range");
        }
    }
}
