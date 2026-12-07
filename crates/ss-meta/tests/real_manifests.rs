use std::path::PathBuf;

use ss_meta::{LaunchContext, VersionProfile, build_launch_args, merge_profiles};
use ss_types::{Arch, JvmTuningPreset, Os, TargetPlatform};

fn fixture_profile(json: &str) -> VersionProfile {
    serde_json::from_str(json).expect("fixture manifest must parse cleanly")
}

fn sample_ctx(
    platform: TargetPlatform,
    java_major: u32,
    jvm_preset: JvmTuningPreset,
) -> LaunchContext {
    LaunchContext {
        instance_name: "Test".to_owned(),
        game_dir: PathBuf::from("/inst/minecraft"),
        libraries_dir: PathBuf::from("/shared/libraries"),
        assets_dir: PathBuf::from("/shared/assets"),
        natives_dir: PathBuf::from("/inst/natives"),
        client_jar: PathBuf::from("/shared/versions/client.jar"),
        log4j_config: None,
        memory_min_mb: 2048,
        memory_max_mb: 6144,
        java_major,
        jvm_preset,
        extra_jvm_args: Vec::new(),
        extra_game_args: Vec::new(),
        player_name: "TestPlayer".to_owned(),
        player_uuid: "0123456789abcdef0123456789abcdef".to_owned(),
        access_token: "token".to_owned(),
        xuid: "123456".to_owned(),
        user_type: "msa".to_owned(),
        window_width: None,
        window_height: None,
        quick_play_server: Some("38.246.35.98:25565".to_owned()),
        demo_mode: false,
        platform,
    }
}

#[test]
fn real_minecraft_1_21_1_plus_neoforge_21_1_264_launch_plan() {
    let mc = fixture_profile(include_str!("fixtures/mc_1.21.1.json"));
    let nf = fixture_profile(include_str!("fixtures/nf21_version.json"));

    assert_eq!(mc.java_version.as_ref().map(|j| j.major_version), Some(21));

    let win = TargetPlatform {
        os: Os::Windows,
        arch: Arch::X64,
    };
    let merged = merge_profiles(&mc, Some(&nf), win, "https://repo1.maven.org/maven2").unwrap();
    assert_eq!(
        merged.main_class,
        "cpw.mods.bootstraplauncher.BootstrapLauncher"
    );

    let args = build_launch_args(
        &merged,
        &sample_ctx(win, 21, JvmTuningPreset::GenerationalZgc),
    );
    assert!(
        args.jvm_args.iter().any(|a| a == "-p"),
        "NeoForge 21.1 must emit JPMS -p module path"
    );
    assert!(args.jvm_args.iter().any(|a| a == "-XX:+UseZGC"));
    assert!(args.jvm_args.iter().any(|a| a == "-XX:+ZGenerational"));
    assert!(
        !args
            .jvm_args
            .iter()
            .any(|a| a == "-XX:+UseCompactObjectHeaders")
    );

    // Verify 1.21.1 + NeoForge 21.1.264 running on Java 25 with default ClientBalanced (8 GB+ friendly G1GC + COH)
    // auto-injects Java 24/25+ compat flags, G1GC tuning, and Compact Object Headers without heavy ZGC overhead.
    let j25_args = build_launch_args(
        &merged,
        &sample_ctx(win, 25, JvmTuningPreset::ClientBalanced),
    );
    assert!(
        j25_args
            .jvm_args
            .iter()
            .any(|a| a == "--sun-misc-unsafe-memory-access=allow")
    );
    assert!(
        j25_args
            .jvm_args
            .iter()
            .any(|a| a == "--enable-native-access=ALL-UNNAMED")
    );
    assert!(j25_args.jvm_args.iter().any(|a| a == "-XX:+UseG1GC"));
    assert!(
        j25_args
            .jvm_args
            .iter()
            .any(|a| a == "-XX:+UseCompactObjectHeaders")
    );
    assert!(!j25_args.jvm_args.iter().any(|a| a == "-XX:+UseZGC"));
    assert!(
        args.jvm_args.iter().all(|a| !a.contains("${")),
        "no unresolved template placeholders allowed in JVM args: {:?}",
        args.jvm_args
    );
    assert!(
        args.game_args.iter().all(|a| !a.contains("${")),
        "no unresolved template placeholders allowed in game args: {:?}",
        args.game_args
    );
    assert!(
        args.game_args
            .windows(2)
            .any(|w| w == ["--quickPlayMultiplayer", "38.246.35.98:25565"])
    );
    assert!(
        args.game_args
            .windows(2)
            .any(|w| w == ["--fml.neoForgeVersion", "21.1.264"])
    );
}

#[test]
fn real_minecraft_26_1_2_vanilla_and_neoforge_26_1_2_82_java_25() {
    let mc = fixture_profile(include_str!("fixtures/mc_26.1.2.json"));
    let nf = fixture_profile(include_str!("fixtures/nf26_version.json"));

    assert_eq!(mc.java_version.as_ref().map(|j| j.major_version), Some(25));

    let linux_x64 = TargetPlatform {
        os: Os::Linux,
        arch: Arch::X64,
    };

    // 1. Vanilla 26.1.2 (without NeoForge)
    let vanilla = merge_profiles(&mc, None, linux_x64, "https://repo1.maven.org/maven2").unwrap();
    assert_eq!(vanilla.main_class, "net.minecraft.client.main.Main");
    let v_args = build_launch_args(
        &vanilla,
        &sample_ctx(linux_x64, 25, JvmTuningPreset::ClientBalanced),
    );
    assert_eq!(
        v_args
            .jvm_args
            .iter()
            .filter(|a| a.as_str() == "--sun-misc-unsafe-memory-access=allow")
            .count(),
        1,
        "Minecraft 26.1.2 Java 25 unsafe memory flag must appear exactly once (never duplicated)"
    );
    assert!(
        v_args
            .jvm_args
            .iter()
            .any(|a| a == "--enable-native-access=ALL-UNNAMED"),
        "Minecraft 26.1.2 Java 25 native access flag must be preserved"
    );
    assert!(v_args.jvm_args.iter().all(|a| !a.contains("${")));

    // 2. NeoForge 26.1.2.82 (with NeoForge)
    let modded =
        merge_profiles(&mc, Some(&nf), linux_x64, "https://repo1.maven.org/maven2").unwrap();
    assert_eq!(modded.main_class, "net.neoforged.fml.startup.Client");
    let m_args = build_launch_args(
        &modded,
        &sample_ctx(linux_x64, 25, JvmTuningPreset::ClientBalanced),
    );
    assert!(
        m_args
            .jvm_args
            .iter()
            .any(|a| a == "--sun-misc-unsafe-memory-access=allow")
    );
    assert!(m_args.jvm_args.iter().all(|a| !a.contains("${")));
    assert!(m_args.game_args.iter().all(|a| !a.contains("${")));
}

#[test]
fn real_manifests_inject_linux_arm64_lwjgl_natives_automatically() {
    let mc26 = fixture_profile(include_str!("fixtures/mc_26.1.2.json"));
    let linux_arm64 = TargetPlatform {
        os: Os::Linux,
        arch: Arch::Arm64,
    };
    let merged =
        merge_profiles(&mc26, None, linux_arm64, "https://repo1.maven.org/maven2").unwrap();
    assert!(
        merged
            .libraries
            .iter()
            .any(|l| l.name.contains("org.lwjgl:lwjgl:") && l.name.contains("natives-linux-arm64")),
        "Linux aarch64 must receive Maven Central natives-linux-arm64 LWJGL jars"
    );
}
