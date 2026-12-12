use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir
        .parent()
        .expect("native crate lives under the repository root");
    let source = manifest_dir.join("android/src/io/github/duskriver/nshmusic");
    let output = repo_root.join("target/android/nsh-music-media.jar");
    for path in [&source, &output] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT", "JAVA_HOME"] {
        println!("cargo:rerun-if-env-changed={key}");
    }

    let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .find_map(env::var_os)
        .map(PathBuf::from)
        .or_else(|| {
            if cfg!(windows) {
                env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("Android/Sdk"))
            } else {
                env::var_os("HOME").map(|path| PathBuf::from(path).join("Library/Android/sdk"))
            }
        })
        .expect("Install the Android SDK and set ANDROID_HOME");
    let android_jar = find_android_jar(&sdk)
        .expect("Install an Android SDK Platform (API 33+, e.g. android-36)");
    println!("cargo:rerun-if-changed={}", android_jar.display());

    let temp = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR for build scripts"));
    let work = temp.join(format!("android-media-{}", std::process::id()));
    let classes = work.join("classes");
    fs::create_dir_all(&classes).expect("Create the Android classes directory");
    fs::create_dir_all(output.parent().unwrap()).expect("Create the Android library directory");

    let java_temp = format!("-J-Djava.io.tmpdir={}", temp.display());
    run(Command::new(java_tool("javac"))
        .arg(&java_temp)
        .args(["--release", "11", "-Xlint:all", "-Werror", "-classpath"])
        .arg(android_jar)
        .arg("-d")
        .arg(&classes)
        .arg(source.join("MediaBridge.java"))
        .arg(source.join("RoomDiscovery.java"))
        .arg(source.join("PlaybackService.java")));

    let jar = work.join("nsh-music-media.jar");
    run(Command::new(java_tool("jar"))
        .arg(java_temp)
        .args(["--create", "--date=2020-01-01T00:00:00Z", "--file"])
        .arg(&jar)
        .arg("-C")
        .arg(&classes)
        .arg("."));
    let jar_bytes = fs::read(&jar).expect("Read the Android media JAR");
    if fs::read(&output).ok().as_deref() != Some(jar_bytes.as_slice()) {
        fs::write(&output, &jar_bytes).expect("Install the Android media JAR");
    }
    fs::remove_dir_all(work).expect("Remove the Android Java compilation intermediates");
}

fn find_android_jar(sdk: &Path) -> Option<PathBuf> {
    for preferred in ["platforms/android-36/android.jar", "platforms/android-36.0/android.jar"] {
        let jar = sdk.join(preferred);
        if jar.is_file() {
            return Some(jar);
        }
    }
    let platforms = fs::read_dir(sdk.join("platforms")).ok()?;
    let mut candidates: Vec<(u32, String, PathBuf)> = platforms
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let rest = name.strip_prefix("android-")?;
            let api: u32 = rest.split('.').next()?.parse().ok()?;
            if api < 33 {
                return None;
            }
            let jar = entry.path().join("android.jar");
            jar.is_file().then_some((api, name, jar))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.pop().map(|(_, _, jar)| jar)
}

fn java_tool(name: &str) -> PathBuf {
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    env::var_os("JAVA_HOME")
        .map(|path| Path::new(&path).join("bin").join(&exe))
        .unwrap_or_else(|| exe.into())
}

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("Could not run {command:?}: {error}"));
    assert!(status.success(), "{command:?} failed with {status}");
}
