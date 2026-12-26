# MemoryBridge

让多个编程助手在同一台电脑上按项目共享记忆。每个助手继续维护自己的原生记忆。MemoryBridge 读取已授权的变更，在收到相关问题时将少量来源片段放进当前会话。

- 本地 SQLite 索引和词法检索，无需向量模型或额外的推理服务。
- 按工作目录、来源和接收端隔离。过滤已经呈现的版本、原生重复和可识别的回流副本。
- 支持 DSH 与 Codex 桌面接入。macOS 控制面板提供预览、暂停、恢复及解除接入。另含 OpenClaw 和 Hermes 的适配代码。
- 日常从原来的桌面图标启动。文件变化后自动同步，无需手工调用搜索工具。助手须先将资料保存到原生来源。

## 在 macOS 构建

需要 Rust 1.89 或更新版本、Xcode 和 Python 3。桌面面板使用 SwiftUI，建议 macOS 14 或更新版本。当前桌面接入主要在 Apple Silicon 上验证。

```sh
cargo build --release --locked
cargo test --locked --lib
export MEMORYBRIDGE_HOME="$HOME/.memorybridge"
bridge="$PWD/target/release/memorybridge"
project_root="$HOME/work/example"
"$bridge" discover
"$bridge" init --project example --root "$project_root" --share dsh,codex --dry-run
```

把 `project_root` 和项目标识换成自己的。请先在 DSH 与 Codex 中正常使用该目录，让原生记忆来源存在。核对预览列出的路径和读取范围。需要手动指定来源时，追加一个或多个 `--source dsh=/absolute/path`、`--source codex=/absolute/path`。初始化会拒绝覆盖已有配置。

```sh
"$bridge" init --project example --root "$project_root" --share dsh,codex
"$bridge" doctor
"$bridge" sync
/usr/bin/python3 -IB scripts/desktop.py --home "$MEMORYBRIDGE_HOME" plan
mkdir -p "$HOME/Applications"
/usr/bin/python3 -IB scripts/build_desktop.py --home "$MEMORYBRIDGE_HOME" --dest "$HOME/Applications/MemoryBridge.app"
```

打开控制面板，核对项目后点“接入桌面版”。控制面板使用本机签名并引用当前源码目录。迁移目录前请先解除接入。关闭面板不影响共享。

| 桌面端 | 接入行为 |
|---|---|
| DSH | 在 `~/.dsh/profiles/desktop/cordis.patch.yml` 中登记独立插件。若当前会话没有热加载，在方便时重新打开应用 |
| Codex | 向 `~/.codex/hooks.json` 添加 `UserPromptSubmit` 和 `PostCompact`。在 [Codex 钩子审核界面](https://developers.openai.com/codex/hooks/#review-and-trust-hooks) 核对实际命令后再选择信任。共用同一配置目录的 CLI 也会读取钩子 |

桌面面板只管理一个已授权给 DSH 和 Codex 的项目。服务通过本机套接字通信，首个合格请求可以唤醒服务。暂停先关闭桌面准入再停止本实例。解除时只清理能够准确识别的桥接条目，保留原生文件和独立索引。

## 中文检索

中文用相邻双字检索，保留英文标识符和数字字段。全角标识符和半角写法可互查。可在本机配置的 `projects[].aliases` 中补充项目术语，例如 `"缩略图": ["thumbnail", "预览小图"]`。同一组词会双向扩展，建议只合并含义明确的表达。原文、事实编号和 token 计量保持原样。

升级后首次同步会刷新检索索引。用桌面面板的预览框检查短句、自然提问和无关问题。过短的提问或仅靠语义转述的内容仍可能漏召回。压缩后重新判断，历史摘要中保留的改写可能和新片段重叠。

## 成本与边界

- `limits.auto`、`limits.session` 和 `limits.results` 分别控制单轮新增文本、压缩区间累计新增文本和返回条数。硬上限分别为 256、1024 和 2，建议根据实际效果调低。
- 默认用 `o200k_base` 本地计量，`utf8_bytes` 可用于保守预算。可选的 `deepseek_v4` 需要用户准备[固定版本的本地分词文件](https://huggingface.co/deepseek-ai/DeepSeek-V4-Flash/blob/60d8d70770c6776ff598c94bb586a859a38244f1/tokenizer.json)，以 `deepseek-v4.json` 保存到状态目录。为 DSH 设置 `limits.agent_meters.dsh` 后，选择 GPT 的轮次使用 GPT 词表，显式字节预算保持不变。
- 预览按新会话计算，回滚投递和额度。真实会话还会检查已见版本。旧内容可能随对话历史再次传给模型。服务端计费、消息格式和缓存另计。
- 只为可信的本机账户与来源启用。状态目录应为 0700，放在工作树和同步盘外。SQLite 内是明文。召回片段会发给所选助手，使用远端模型时会进入远端请求。
- 用户级钩子会收到宿主事件。本地入口对工作目录和项目授权进行过滤。来源或服务不可用时，宿主继续原有流程。其他工作树和嵌套仓库需单独授权。
- 词法检索、敏感信息规则和转述识别存在局限。撤回原文不能删除已经进入其他助手历史的副本。请勿上传运行状态、真实记忆、主机配置或本机绑定的应用包。
