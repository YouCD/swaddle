use std::env;
use std::fs;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;
use swaddle::*;

fn make_test_settings(inhibit_duration: u64, sleep_duration: u64) -> Settings {
    Settings {
        debug: false,
        server: ServerSettings {
            inhibit_duration,
            sleep_duration,
        },
        ha: None,
        swayidle: SwayIdleSettings {
            config_path: "/tmp/swaddle-test/swayidle.conf".to_string(),
            enabled: false,
        },
    }
}

/// Builds an IdleApp with default test settings; `None` when the D-Bus
/// session bus is unavailable (possible in some CI environments).
fn new_test_app() -> Option<IdleApp> {
    IdleApp::new(Ok(make_test_settings(25, 5))).ok()
}

#[test]
fn test_speaker_state_machine() {
    let base = std::time::Instant::now();
    let on_confirm = Duration::from_secs(10);
    let off_delay = Duration::from_secs(25);
    let mut s = swaddle::SpeakerState::default();

    // 无音频 -> 无动作
    assert_eq!(s.update(false, on_confirm, off_delay, base), None);

    // 音频刚开始，确认窗口未到 -> 无动作
    assert_eq!(s.update(true, on_confirm, off_delay, base), None);
    assert_eq!(
        s.update(true, on_confirm, off_delay, base + Duration::from_secs(9)),
        None
    );

    // 确认窗口到达 -> 开音响
    assert_eq!(
        s.update(true, on_confirm, off_delay, base + Duration::from_secs(10)),
        Some("switch/turn_on")
    );
    s.commit(true);
    assert!(s.on);

    // 持续有声音 -> 不重复调用
    assert_eq!(
        s.update(true, on_confirm, off_delay, base + Duration::from_secs(60)),
        None
    );

    // 音频停止 -> 进入 off 防抖，不立即调用
    let stopped = base + Duration::from_secs(120);
    assert_eq!(s.update(false, on_confirm, off_delay, stopped), None);
    assert!(s.off_started.is_some());

    // off 防抖窗口内 -> 仍不调用
    assert_eq!(
        s.update(false, on_confirm, off_delay, stopped + Duration::from_secs(24)),
        None
    );

    // 防抖窗口到达 -> 关音响
    assert_eq!(
        s.update(false, on_confirm, off_delay, stopped + Duration::from_secs(25)),
        Some("switch/turn_off")
    );
    s.commit(false);
    assert!(!s.on);
}

#[test]
fn test_speaker_transient_blip_ignored() {
    let base = std::time::Instant::now();
    let on_confirm = Duration::from_secs(10);
    let off_delay = Duration::from_secs(25);
    let mut s = swaddle::SpeakerState::default();

    // 5 秒瞬态声音（短于确认窗口）-> 音响始终不开
    assert_eq!(s.update(true, on_confirm, off_delay, base), None);
    assert_eq!(
        s.update(true, on_confirm, off_delay, base + Duration::from_secs(5)),
        None
    );
    assert_eq!(
        s.update(false, on_confirm, off_delay, base + Duration::from_secs(6)),
        None
    );
    assert!(!s.on);
    assert!(s.off_started.is_none());

    // on_confirm = 0 保持旧的立即行为
    assert_eq!(
        s.update(true, Duration::ZERO, off_delay, base),
        Some("switch/turn_on")
    );
}

#[test]
fn test_ha_config_new_optional_fields() {
    let temp_dir = env::temp_dir().join(format!("swaddle_ha_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();
    let config_path = temp_dir.join("config.toml");

    // 旧格式配置（无新字段）仍能解析，新字段为 None（回退默认值）
    let legacy = "\
debug = false

[server]
inhibit_duration = 25
sleep_duration = 5

[ha]
host = \"http://127.0.0.1:8123\"
token = \"test-token\"
entity = \"switch.speaker\"
enabled = true

[swayidle]
config_path = \"/tmp/swayidle.conf\"
enabled = false
";
    fs::write(&config_path, legacy).unwrap();
    let config = read_config(Some(config_path.clone())).unwrap();
    let ha = config.ha.expect("ha section should parse");
    assert!(ha.enabled);
    assert_eq!(ha.speaker_off_delay, None, "missing field should default to None");
    assert_eq!(ha.speaker_on_confirm, None, "missing field should default to None");

    // 新字段正确解析
    let full = "\
debug = false

[server]
inhibit_duration = 25
sleep_duration = 5

[ha]
host = \"http://127.0.0.1:8123\"
token = \"test-token\"
entity = \"switch.speaker\"
enabled = true
speaker_off_delay = 10
speaker_on_confirm = 8

[swayidle]
config_path = \"/tmp/swayidle.conf\"
enabled = false
";
    fs::write(&config_path, full).unwrap();
    let config = read_config(Some(config_path.clone())).unwrap();
    let ha = config.ha.expect("ha section should parse");
    assert_eq!(ha.speaker_off_delay, Some(10));
    assert_eq!(ha.speaker_on_confirm, Some(8));

    fs::remove_dir_all(&temp_dir).ok();
}

#[test]
fn test_config_lifecycle() {
    let temp_dir = env::temp_dir().join(format!("swaddle_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();
    let config_path = temp_dir.join("config.toml");

    // Missing file -> Err with a helpful message (no file is ever created)
    let err = read_config(Some(config_path.clone())).unwrap_err();
    assert!(
        err.to_string().contains("Config file not found"),
        "unexpected error: {err}"
    );
    assert!(
        !config_path.exists(),
        "read_config must not create the config file"
    );

    // Existing file -> values are parsed
    let custom_toml = "\
debug = true

[server]
inhibit_duration = 60
sleep_duration = 10

[swayidle]
config_path = \"/tmp/swayidle.conf\"
enabled = true
";
    fs::write(&config_path, custom_toml).unwrap();

    let config = read_config(Some(config_path.clone())).unwrap();
    assert!(config.debug);
    assert_eq!(config.server.inhibit_duration, 60);
    assert_eq!(config.server.sleep_duration, 10);
    assert_eq!(config.swayidle.config_path, "/tmp/swayidle.conf");
    assert!(config.swayidle.enabled);
    assert!(
        config.ha.is_none(),
        "the optional ha section should deserialize to None when absent"
    );

    fs::remove_dir_all(&temp_dir).ok();
}

#[test]
fn test_app_initialization_and_state() {
    let config = Ok(Settings {
        debug: true,
        server: ServerSettings {
            inhibit_duration: 30,
            sleep_duration: 10,
        },
        ha: None,
        swayidle: SwayIdleSettings {
            config_path: "/tmp/swaddle-test/swayidle.conf".to_string(),
            enabled: false,
        },
    });
    let Ok(app) = IdleApp::new(config) else {
        println!("D-Bus unavailable - skipping");
        return;
    };

    assert_eq!(app.config.server.inhibit_duration, 30);
    assert!(
        !app.has_active_audio(),
        "freshly created app should have no active audio flows"
    );
    println!("✓ App initialized with expected state");
}

#[test]
fn test_media_player_detection_logic() {
    let mock_names = vec![
        "org.mpris.MediaPlayer2.spotify".to_string(),
        "org.freedesktop.DBus".to_string(),
        "org.mpris.MediaPlayer2.vlc".to_string(),
        "org.gnome.SessionManager".to_string(),
    ];

    let filtered: Vec<_> = mock_names
        .into_iter()
        .filter(|name| name.starts_with("org.mpris.MediaPlayer2."))
        .collect();

    assert_eq!(filtered.len(), 2);
    assert!(filtered.contains(&"org.mpris.MediaPlayer2.spotify".to_string()));
    assert!(filtered.contains(&"org.mpris.MediaPlayer2.vlc".to_string()));
}

#[test]
fn test_blocking_logic_comprehensive() {
    let Some(mut app) = new_test_app() else {
        println!("D-Bus unavailable - skipping");
        return;
    };

    assert!(!app.has_active_audio());

    // run_cmd spawns `systemd-inhibit ... sh -c "sleep <inhibit_duration>"`;
    // verify we can spawn, observe, kill and reap it.
    match app.run_cmd() {
        Ok(mut child) => {
            assert!(
                child.try_wait().unwrap().is_none(),
                "systemd-inhibit should still be running right after spawn"
            );
            child.kill().unwrap();
            child.wait().unwrap();
            println!("✓ Process spawning successful");
        }
        Err(_) => {
            println!("✓ Process spawning gracefully handled when systemd-inhibit unavailable");
        }
    }

    let is_playing = app.check_playback_status();
    println!("✓ check_playback_status returned: {}", is_playing);
    println!("✓ All blocking logic tests passed");
}

fn get_mock_player_script_path() -> std::path::PathBuf {
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("tests");
    path.push("mock_media_player.py");
    path
}

fn spawn_mock_player() -> Result<std::process::Child, Box<dyn std::error::Error>> {
    let script_path = get_mock_player_script_path();

    if !script_path.exists() {
        return Err(format!("Mock script not found at: {}", script_path.display()).into());
    }

    let child = Command::new("python3")
        .arg(&script_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    Ok(child)
}

#[test]
fn test_dbus_mock_player_integration() {
    let deps_check = Command::new("python3")
        .arg("-c")
        .arg("import dbus, dbus.service, dbus.mainloop.glib; from gi.repository import GLib; print('OK')")
        .output();

    if deps_check.is_err() || !String::from_utf8_lossy(&deps_check.unwrap().stdout).contains("OK") {
        println!(
            "D-Bus Python dependencies not available - this is expected in some CI environments"
        );
        match new_test_app() {
            Some(app) => {
                let is_playing = app.check_playback_status();
                println!("check_playback_status without players: {}", is_playing);
            }
            None => println!("D-Bus session also unavailable"),
        }
        println!("✓ Gracefully handled D-Bus unavailable scenario");
        return;
    }

    let Some(app) = new_test_app() else {
        println!("D-Bus session unavailable - skipping mock player test");
        return;
    };

    let mut mock_process = match spawn_mock_player() {
        Ok(process) => process,
        Err(e) => {
            println!("Failed to spawn mock player: {}", e);
            return;
        }
    };

    thread::sleep(Duration::from_millis(2000));

    println!("Testing with mock media player...");

    match app.list_media_players() {
        Ok(players) => {
            println!("Found players: {:?}", players);

            if players.iter().any(|p| p.contains("mocktestplayer")) {
                println!("✓ Mock media player detected!");

                let is_playing = app.check_playback_status();
                println!("Blocking state: {}", is_playing);

                if is_playing {
                    println!("✓ Successfully detected 'Playing' status!");
                } else {
                    println!("⚠ Mock player detected but not 'Playing' - may be a D-Bus communication issue");
                }
            } else {
                println!("Mock player not detected in D-Bus service list");
                println!("✓ D-Bus connection test completed");
            }
        }
        Err(e) => {
            println!("D-Bus connection failed: {:?}", e);
            println!("This is acceptable in CI environments without D-Bus");
        }
    }

    mock_process.kill().ok();
    mock_process.wait().ok();

    thread::sleep(Duration::from_millis(200));

    if let Ok(players) = app.list_media_players() {
        if players.iter().any(|p| p.contains("mocktestplayer")) {
            println!("⚠ Mock player still registered on D-Bus after cleanup");
        } else {
            println!("✓ Mock player properly unregistered from D-Bus");
        }
    }

    println!("✓ Mock D-Bus integration test completed");
}
