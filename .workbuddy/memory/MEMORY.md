# Folio 轻笺 · 项目长期约定

- 文档真源是 `AGENTS.md`（README.md、docs/PRD.md 需与之同步；旧版飞桨/Python 描述一律以 AGENTS.md 和当前代码/CI 为准）。
- CI 运行在 GitHub Actions 上；本机不负责安装 Rust 工具链，也不强求本地复现完整 CI。AI/开发方只负责写代码与文档，构建验证交给 GitHub。
- 本地若需验证，可用已有的 Bun（`/c/Users/admin/.bun/bin/bun`，v1.4.4）跑前端 `bun install && bunx tsc --noEmit && bun ./scripts/build.ts`；Rust 步骤本机无 cargo/rustc，跳过即可。
- 推送 `main` 会触发 release-cross-platform.yml 自动发版；不要擅自 push。
