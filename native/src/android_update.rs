use nsh_core::prelude::*;

/// APK version checks and compatibility with releases predating NSH APK manifests.
#[module]
pub struct AndroidUpdate;

#[module]
impl AndroidUpdate {
    /// Check versionName too, before NSH stages and opens the verified download.
    pub async fn verify_downloaded(version: String) -> Result<(), String> {
        #[cfg(target_os = "android")]
        {
            let dir = nsh_core::data_dir()
                .ok_or("Android app data is unavailable")?
                .join("updates");
            nsh_core::element::blocking(move || {
                with_download(&dir, |path| apk::verify_package(path, &version))
            })
            .await
            .map_err(|error| error.to_string())?
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = version;
            Err("APK updates are available on Android".into())
        }
    }

    /// For legacy link-only manifests. Returns false if the app left the foreground.
    pub async fn download_and_install(version: String, url: String) -> Result<bool, String> {
        #[cfg(target_os = "android")]
        {
            apk::download_and_install(version, url).await
        }

        #[cfg(not(target_os = "android"))]
        {
            let _ = (version, url);
            Err("APK updates are available on Android".into())
        }
    }
}

// NSH 0.12 exposes no archive path. After downloadUpdate it prunes obsolete
// downloads and keeps updates/download-<sha256>. Never guess between files.
// PackageManager needs an .apk suffix. Android can deny hard links even
// within private storage, so use a temporary copy and leave NSH's file alone.
// NSH rechecks the selected archive's digest and size when staging it.
#[cfg(any(target_os = "android", test))]
fn with_download(
    dir: &std::path::Path,
    verify: impl FnOnce(&std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    use std::{fs, io};
    let error = |e: io::Error| e.to_string();
    let mut archive = None;
    for entry in fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        let name = entry.file_name();
        let Some(hash) = name.to_str().and_then(|s| s.strip_prefix("download-")) else {
            continue;
        };
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !entry.file_type().map_err(error)?.is_file() || archive.is_some() {
                return Err("Unexpected Android update archive".into());
            }
            archive = Some(entry.path());
        }
    }
    let archive = archive.ok_or("No downloaded Android update")?;
    let temp = tempfile::tempdir_in(dir).map_err(error)?;
    let apk = temp.path().join("update.apk");
    fs::copy(archive, &apk).map_err(|e| format!("Copy APK for version check: {e}"))?;
    verify(&apk)
}

#[test]
fn verify_only_one_complete_download_and_clean_up_on_rejection() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let name = format!("download-{}", "a".repeat(64));
    fs::write(root.join(format!("{name}.part")), "partial").unwrap();
    assert!(with_download(root, |_| panic!()).is_err());
    fs::write(root.join(&name), "apk").unwrap();
    let result = with_download(root, |path| {
        assert!(path.ends_with("update.apk"));
        assert_eq!(fs::read(path).unwrap(), b"apk");
        fs::write(path, "changed copy").unwrap();
        Err("wrong version".into())
    });
    assert_eq!(result.unwrap_err(), "wrong version");
    assert_eq!(fs::read(root.join(name)).unwrap(), b"apk");
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    fs::write(root.join(format!("download-{}", "b".repeat(64))), "other").unwrap();
    assert!(with_download(root, |_| panic!()).is_err());
}

#[cfg(target_os = "android")]
mod apk {
    use std::{
        fs::{self, File},
        io::{self, Read, Write},
        path::{Path, PathBuf},
        time::Duration,
    };

    use nsh_android::jni::objects::{JString, JValue};
    use nsh_core::{
        element::{blocking, lifecycle, open_path},
        platform::Lifecycle,
    };
    use sha2::{Digest, Sha256};
    use tempfile::NamedTempFile;

    const APK_NAME: &str = "nsh-music-android.apk";
    const RELEASES: &str = "https://github.com/Duskriver/nsh-music/releases/download";

    pub(super) async fn download_and_install(version: String, url: String) -> Result<bool, String> {
        let cache = nsh_core::cache_dir().ok_or("Android update cache is unavailable")?;
        let path = blocking(move || prepare(&cache.join("updates"), &version, &url))
            .await
            .map_err(|error| error.to_string())??;
        if lifecycle() != Lifecycle::Active {
            return Ok(false);
        }
        // NSH uses its FilesProvider to grant the system installer read access to the APK.
        open_path(path).await?;
        Ok(true)
    }

    fn prepare(cache: &Path, version: &str, url: &str) -> Result<PathBuf, String> {
        let base = format!("{RELEASES}/v{version}");
        if version.is_empty()
            || !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte))
            || url != format!("{base}/{APK_NAME}")
        {
            return Err("Android update URL does not name an NSH Music release APK".into());
        }

        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .new_agent();
        let checksums = agent
            .get(format!("{base}/sha256sums"))
            .call()
            .and_then(|mut response| {
                response
                    .body_mut()
                    .with_config()
                    .limit(16 * 1024)
                    .read_to_string()
            })
            .map_err(|error| error.to_string())?;
        let expected = checksums
            .lines()
            .filter_map(|line| line.split_once(char::is_whitespace))
            .find_map(|(hash, file)| {
                (file.trim().trim_start_matches('*') == APK_NAME).then_some(hash)
            })
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("Missing SHA-256 for the Android release APK")?
            .to_ascii_lowercase();

        fs::create_dir_all(cache).map_err(|error| error.to_string())?;
        let path = cache.join(APK_NAME);
        if File::open(&path)
            .and_then(|file| copy_and_hash(file, io::sink()))
            .ok()
            .as_deref()
            == Some(expected.as_str())
        {
            verify_package(&path, version)?;
            return Ok(path);
        }

        let mut response = agent.get(url).call().map_err(|error| error.to_string())?;
        let mut download =
            NamedTempFile::with_suffix_in(".apk", cache).map_err(|error| error.to_string())?;
        let actual = copy_and_hash(response.body_mut().as_reader(), &mut download)
            .map_err(|error| error.to_string())?;
        if actual != expected {
            return Err("Android update SHA-256 does not match the release".into());
        }
        download.flush().map_err(|error| error.to_string())?;
        verify_package(download.path(), version)?;
        download.persist(&path).map_err(|error| error.to_string())?;
        Ok(path)
    }

    fn copy_and_hash(mut source: impl Read, mut destination: impl Write) -> io::Result<String> {
        let mut hash = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                return Ok(hash
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect());
            }
            let chunk = &buffer[..count];
            destination.write_all(chunk)?;
            hash.update(chunk);
        }
    }

    pub(super) fn verify_package(path: &Path, version: &str) -> Result<(), String> {
        let path = path.to_str().ok_or("APK cache path is not UTF-8")?;
        let matches = crate::android::with_context(|env, context| {
            let manager = env
                .call_method(
                    context,
                    "getPackageManager",
                    "()Landroid/content/pm/PackageManager;",
                    &[],
                )?
                .l()?;
            let path = env.new_string(path)?;
            let info = env
                .call_method(
                    &manager,
                    "getPackageArchiveInfo",
                    "(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;",
                    &[JValue::Object(&path), JValue::Int(0)],
                )?
                .l()?;
            if info.is_null() {
                return Ok(false);
            }
            let installed = JString::from(
                env.call_method(context, "getPackageName", "()Ljava/lang/String;", &[])?
                    .l()?,
            );
            let apk_package = JString::from(
                env.get_field(&info, "packageName", "Ljava/lang/String;")?
                    .l()?,
            );
            let apk_version = JString::from(
                env.get_field(&info, "versionName", "Ljava/lang/String;")?
                    .l()?,
            );
            if apk_version.is_null() {
                return Ok(false);
            }
            let installed: String = env.get_string(&installed)?.into();
            let apk_package: String = env.get_string(&apk_package)?.into();
            let apk_version: String = env.get_string(&apk_version)?.into();
            Ok(apk_package == installed && apk_version == version)
        })
        .map_err(|error| error.to_string())?;
        matches
            .then_some(())
            .ok_or_else(|| "APK package or version does not match the offered update".into())
    }
}
