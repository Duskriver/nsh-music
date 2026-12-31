# 发布 nsh-music

从最新的 main 开始，先提交本次要发布的功能改动。下例中的版本号换成比当前版本更高的 X.Y.Z。版本脚本需要 Python 3.11 或更新版本。

```sh
version=0.1.11
python3 scripts/release.py --bump "$version"
python3 scripts/release.py --check "v$version"
nsh check && nsh build && nsh test
```

脚本同步应用、原生模块和两份锁文件的版本号，并递增本地 build。正式打包沿用 Release 工作流运行编号作为 build，确保 Android 可以覆盖升级。可在 `releases/vX.Y.Z.md` 写本次更新说明，发布时会附上下载指南。

确认测试通过、检查差异并提交版本文件和更新说明后，执行以下命令。

```sh
git tag -a "v$version" -m "NSH Music v$version"
git push --atomic origin main "refs/tags/v$version"
```

在 GitHub Actions 的 Release 工作流中，手动运行时留空 release_tag 只构建。失败时优先重跑失败的任务。如果需要用 main 上修正的工作流重打未发布的标签，手动运行并填写该标签。构建始终使用标签指向的代码。上传中断可以重试草稿，已公开版本不会被覆盖。

发布后核对 GitHub Latest、sha256sums 和 latest.json 中的版本、平台与下载地址。

## NSH 升级与验证

升级 NSH 时，用 `nsh --version` 核对本机版本。CI 和发布工作流从 `native/Cargo.lock` 读取 `nsh-core` 版本，`python3 scripts/release.py --check` 会检查 `nsh.lock` 中的 `nsh-extra` 是否与它一致，以及 `minRuntime` 是否超出构建版本。框架升级需要发布新的原生应用。

桌面性能场景单独放在 `.bench`，日常 `nsh test` 不会运行。用下面的命令在 macOS 原生宿主上测量播放、滚动和页面切换。Linux 上将 `macos` 换成 `linux`。

```sh
nsh test --target macos --headless --fps -v .bench/desktop.test.tsx
```

浏览器使用演示后端。常规测试运行时会链接本机原生模块，无法发现 Web 打包时缺失的导入。改动原生模块或平台判断后，在装有 Chromium 系浏览器和 Rust 的 `wasm32-unknown-unknown` 目标的环境运行以下测试。Web 构建需要 `llvm-ar` 和与构建日志中版本一致的 `wasm-bindgen` CLI。

```sh
nsh test --target web tests/room.test.tsx tests/playback.test.tsx --filter 'browser playback'
```

## 原生接口与登录兼容性

`nsh check` 之后运行 `python3 scripts/check-native-api.py`。CI 也执行这一步。基线 `compat/v0.1.10` 中的 `nsh-api` 由 NSH 0.12.0 在发布标签 `v0.1.10`（`dacbcdac`）的 `native` 上执行 `nsh compat record` 生成。旁边的最小 Cargo 包只用于读取基线名称和版本。

私有原生包与应用共用版本号。脚本在临时副本中沿用基线记录，模拟同一版本线的下一补丁版本，执行 `nsh compat record` 和 `nsh compat check --baseline`。应用与锁文件保持原版本。新增接口仍需更新 `Version.api()` 并兼容旧宿主。更新基线时，从已发布标签的独立检出目录生成记录，保留包名、版本和完整 `nsh-api`，再更新脚本中的基线路径。

升级 `nsh-secure-storage` 时，用临时账号分别验证旧版保存后新版读取、新版保存后旧版读取、切换账号和退出登录。macOS 沿用登录钥匙串，iOS 沿用仅本设备解锁时可读的条目，Windows 和 Android 沿用旧版文件与跨进程锁。Linux 继续直接使用 Secret Service，保持凭据名称和终端构建依赖不变。

验证 iOS 系统媒体状态时，可在安装了 iOS 模拟器的 macOS 上运行以下命令。真机发布前还需确认锁屏播放和控制中心的播放、暂停操作。

```sh
nsh test --target ios --headless tests/mobile.test.tsx --filter 'iOS system media session'
```

## Android 更新兼容性

发布时保持下载地址 `vX.Y.Z/nsh-music-android.apk` 和同目录的 `sha256sums`。工作流用同一份签名 APK 生成清单的 `sha256` 和 `size`，再恢复旧版要求的文件名。将来启用清单签名时，要在调整 URL 后对最终文件签名。

新客户端点击下载后由 NSH 校验、暂存和打开安装器。原生 API 6 额外检查 APK 的包名和 versionName。NSH 0.12 未公开已下载归档的路径，升级框架时需复核 `native/src/android_update.rs` 对 `updates/download-<sha256>` 的识别。识别失败时停止安装。仅含链接的旧 GitHub 清单沿用旧版校验流程。

发布前分别从旧客户端和新客户端验证升级。检查拒绝安装权限后能重试、下载时切后台不会自动打开安装器、损坏包和版本不符的包无法安装。播放时切换歌词、暂停、恢复和退后台，确认屏幕常亮随歌词页面释放且后台音频继续。
