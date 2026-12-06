# 贡献指南 / Contributing to SuperDesk

感谢你对 SuperDesk 的关注！无论是修复 Bug、改进文档、还是提交新功能，我们都非常欢迎。  
Thank you for your interest in SuperDesk! Bug fixes, documentation improvements, and new features are all welcome.

## 开发环境 / Development Setup

- **Node.js** >= 18（服务端 `server/` 与前端构建 `frontend/`）
- **Rust** stable + Tauri CLI（原生客户端 `native/`）

```bash
# 1. 安装服务端依赖并运行测试
npm install
npm test

# 2. 构建前端界面
cd frontend && npm install && npm run build:web && npm run build:native

# 3. 运行原生客户端
cd ../native && cargo tauri dev
```

## 代码规范与隐私安全 / Guidelines & Security

1. **禁止提交任何敏感信息**：请勿在代码、注释或配置中硬编码个人域名、内网 IP、密钥、Token 或密码。
2. **飞行记录仪规范**：新增诊断事件时，严禁记录按键内容、剪贴板文本、密码、令牌或屏幕画面。
3. **测试验证**：提交前请确保 `npm test` 全部通过；修改 Rust 代码请确保 `cargo check` / `cargo test` 通过。

## 提交流程 / Pull Request Process

1. Fork 本仓库并从 `main` 创建特性分支（`feat/your-feature` 或 `fix/your-fix`）。
2. 提交清晰的 Commit 信息，描述改动目的与验证方式。
3. 发起 Pull Request，填写 PR 模板中的检查清单。
