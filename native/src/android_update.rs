use nsh_core::prelude::*;

/// Downloads and opens a release APK in Android's package installer.
#[module]
pub struct AndroidUpdate;

#[module]
impl AndroidUpdate {
    /// Verifies the download before opening it. Returns false if the app left the foreground.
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

#[cfg(target_os = "android")]
mod apk {
    use std::{
        fs::{self, File},
        io::{self, Read, Write},
        path::{Path, PathBuf},
        time::Duration,
    };

    use jni::objects::{JString, JValue};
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

    fn verify_package(path: &Path, version: &str) -> Result<(), String> {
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
