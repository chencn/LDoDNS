# LDoDNS Windows 发布说明

1. 修改根目录 `VERSION`（`X.Y.Z`），合入 `main`。
2. `Release Tag` 创建 `v<version>` 标签并触发 `Release`。
3. `release-windows.yml` 在 `windows-2022` 上构建 `x86_64-pc-windows-msvc`，生成 `LDoDNS-<version>-windows-x64-setup.exe` 与签名的 `appcast-windows.xml`，上传为草稿资产。
4. `publish.mjs` 生成 `SHA256SUMS` 并把全部资产挂到同一个 draft release。
5. 人工核对后发布该 Release，`releases/latest/download` 即指向新版本。

所需 secret：在 GitHub **Settings → Secrets and variables → Actions → Repository secrets** 添加 `LDODNS_UPDATE_PRIVATE_KEY`（base64 32 字节 Ed25519 种子）。公钥由构建脚本从私钥自动推导，不需要单独配置。
可选 secrets：`WINDOWS_CERTIFICATE`、`WINDOWS_CERTIFICATE_PASSWORD`（不配则不签 Authenticode）。
