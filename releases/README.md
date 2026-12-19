# 发布 nsh-music

从最新的 main 开始，先提交本次要发布的功能改动。下例中的版本号换成比当前版本更高的 X.Y.Z。版本脚本需要 Python 3.11 或更新版本。

```sh
version=0.1.11
python3 scripts/release.py --bump "$version"
python3 scripts/release.py --check "v$version"
nsh check && nsh build && nsh test
```

脚本同步应用、原生模块、两份锁文件和设置页的备用版本号，并递增本地 build。正式打包沿用 Release 工作流运行编号作为 build，确保 Android 可以覆盖升级。可在 `releases/vX.Y.Z.md` 写本次更新说明，发布时会附上下载指南。

确认测试通过、检查差异并提交版本文件和更新说明后，执行以下命令。

```sh
git tag -a "v$version" -m "NSH Music v$version"
git push --atomic origin main "refs/tags/v$version"
```

在 GitHub Actions 的 Release 工作流中，手动运行时留空 release_tag 只构建。失败时优先重跑失败的任务。如果需要用 main 上修正的工作流重打未发布的标签，手动运行并填写该标签。构建始终使用标签指向的代码。上传中断可以重试草稿，已公开版本不会被覆盖。

发布后核对 GitHub Latest、sha256sums 和 latest.json 中的版本、平台与下载地址。
