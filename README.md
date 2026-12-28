# MemoryBridge 0.4.0

多个 Agent 可以共用一个本地检索索引。DSH、Codex、OpenClaw 和 Hermes 继续维护各自的原生记忆。宿主保存或修订记忆后，运行中的服务自动更新索引、词表和来源记录。只有当其他宿主提问并且有足够依据时，才补充相关原文。

- 本地 SQLite FTS5。无需额外模型、向量服务、网络检索或每项目自建词典。
- 按当前目录和问题找候选。当前项目优先，通用偏好按相关性使用。明确点名其他项目，或有完整技术标识等强证据时，才考虑其他项目的资料并加上来源提示。
- 只读原生来源。共享状态、投递记录、索引和可选词典保存在独立目录。

## macOS 桌面更新

[下载 0.4.0](https://github.com/PangJayoo/MemoryBridge/releases/tag/v0.4.0) · Apple Silicon · macOS 14 或更高版本 · 需要系统 Python 3 和 Xcode 命令行工具。

已迁移的桌面版只需要一个 App。打开应用菜单中的“检查更新…”或齿轮图标。默认每天检查并下载正式版本，安装前由用户确认。可以开启“空闲时自动安装”，当两个宿主均至少 5 分钟没有共享请求时，在下一次调度尝试安装。日常使用 DSH 和 Codex 时可以关闭面板。

| 场景 | 操作 |
|---|---|
| 已接入的 0.4.x | 用面板检查更新。相同或更低版本会跳过安装 |
| 使用固定入口的 0.3.x | 按下方说明进行一次迁移，再从面板更新 |
| 首次安装或使用独立的源码目录 | 从下方离线预览和桌面接入开始。Release 中的 App 是更新包，需已有本机共享库与面板设置 |

更新清单和程序包分别使用 Ed25519 签名。客户端只从固定仓库获取清单、签名和指定版本的程序包，不随更新请求发送记忆、词表、配置或问题。安装前校验签名、散列、应用标识和版本。共享库位于用户的 Application Support 目录。切换前生成独立的 SQLite 快照，切换后核对来源、有效记录、会话预算与去重回执。自检失败会恢复旧版，故障版本暂停自动重试。更新意外中断后，面板或下次桌面提问可以触发恢复。切换期间宿主仍可使用原生记忆。

### 已接入的 0.3.x 首次迁移

迁移工具适用于安装在 `~/Applications/MemoryBridge.app` 的旧版正式面板。原程序目录须位于当前用户主目录下，包含 `bin/memorybridge`、适配器、两份桌面脚本及原共享库子目录。需启用 DSH、Codex，所有来源健康，应用与数据位于同一磁盘。请保留旧程序目录及原来的命令路径。独立源码构建、外置状态目录及离线预览版请先保留原有入口和数据，勿直接覆盖安装。

从受信任的 0.4.0 源码构建验签器，下载本页 Release 的 ZIP、`update.json` 和 `update.json.sig` 到同一目录。确认已独立核实发布公钥，并将其 Base64 值设为 `MB_PUBLIC_KEY`，把下载目录设为 `MB_RELEASE_DIR`。在独立的 0.4.0 源码目录执行以下命令。

```sh
mkdir -p target
xcrun swiftc tools/UpdateVerifier.swift -o target/UpdateVerifier
/usr/bin/python3 -IB scripts/migrate_macos.py \
  --release "${MB_RELEASE_DIR:?}" --public-key "${MB_PUBLIC_KEY:?}" \
  --verifier "$PWD/target/UpdateVerifier"
```

迁移成功后，旧入口将连接到 App 内的运行程序和外置共享库。个人设置、索引、备份均保存在本机。备份包含私人内容，请妥善保管。

### 发布者

用 `scripts/build_bundle.py` 构建仅包含通用程序的 App。使用本地的 Sparkle `sign_update` 和 `scripts/release.py` 在本机签名、复验。发布只需 ZIP、清单和清单签名三个文件。保留同一发布公钥，私钥应独立保存。当前程序包使用本机 ad hoc 代码签名，未做 Apple Developer ID 签名与公证。首次在其他 Mac 上打开时须遵循系统安全提示。

## 先离线预览

需要 Rust 1.89 或更高版本。在仓库根目录构建命令行程序。macOS 桌面接入还需要 Python 3，图形面板需要 Xcode 和 macOS 14 或更高版本。

```sh
cargo build --release --locked
```

建议使用新的私有状态目录，保留旧版状态和原来的桌面绑定。0.3 首次打开旧状态会升级到 schema 5，旧程序无法直接打开升级后的数据库。

下面的示例读取 DSH 和 Codex 已保存的原生记忆。命令在程序目录中执行。将 `work` 改为允许发起请求的目录，将 `repo` 改为其中一个实际项目。

```sh
umask 077
mb="$PWD/target/release/memorybridge"
home="$HOME/.memorybridge-library"
work="$HOME/work"
repo="$work/example"
"$mb" --home "$home" init --library --root "$work" --share dsh,codex --dry-run
"$mb" --home "$home" init --library --root "$work" --share dsh,codex
"$mb" --home "$home" sync
"$mb" --home "$home" status
python3 -IB scripts/desktop.py --home "$home" preview --offline --agent codex --cwd "$repo"
```

最后一条命令从标准输入读取问题。输入一行文字后，在新行按 Ctrl+D 完成预览。

`--dry-run` 只预检来源，不写配置。`init` 拒绝覆盖现有配置。离线预览查询已同步的索引，每次按一个新会话计算，无需服务或桌面插件。它不会扣减会话额度，也不会写入投递记录。索引仅代表最后一次同步的状态。

## 一次配置，自动发现

| 设置 | 作用 |
|---|---|
| `init --library` | 建一个共享库。省略 `--share` 时发现四种宿主的默认来源并允许它们作为接收端。实际自动注入还需要相应宿主适配器。 |
| `--root` | 允许提问的目录树，默认主目录。它不是记忆来源的过滤器。只读取注册的原生记忆目录，不遍历项目源码。 |
| `--share` | 接收端清单。自动发现时也限定参与发现的宿主。来源自己的 `targets` 可以进一步收窄。 |
| `--source agent=/path` | 可多次指定，替换默认发现。DSH 可绑定带 `.workspace` 的单目录，或包含多个目录的目录树首层。 |
| 不加 `--library` | 沿用单项目配置。项目根目录、来源和接收端保持原约束。 |

| 来源 | 共享库读取范围 |
|---|---|
| DSH | 发现 `.dsh/memories` 下有合法工作区标记的目录，按原生 ID 更新有效记忆。旧版 `memory-core.db` 仅在可稳定只读时读取有效的非置顶模型记录。活跃的写日志会暂时停用该来源。 |
| Codex | 从 `memories` 和 `memories_v2` 的任务分组读取作用目录、可复用知识、失败经验和有范围的偏好。全局摘要只取明确的用户偏好条目。读取符合条件的补充笔记。默认不采集运行记录。 |
| Hermes | 读取原生 `MEMORY.md` 和 `USER.md`，按独立记忆块拆分。 |
| OpenClaw | 读取默认 workspace 的 `MEMORY.md` 和 `memory` 一级笔记。默认排除按日期归档的日记。 |

优先采用宿主的 `DSH_HOME`、`CODEX_HOME`、`HERMES_HOME` 和 `OPENCLAW_STATE_DIR`。其他 profile 可显式指定来源。来源中有 `cwd` 时使用完整路径标识项目，同名不同目录分别处理。只有项目名的笔记在名称有歧义时不会自动升为本项目资料。没有工作区的普通笔记视为全局候选，建议将项目专属事实放在有工作区标记的来源。明确私有、已撤回、生成副本和命中风险过滤的内容不会作为独立证据。遇到不完整或不稳定的来源会暂停该来源。

## 桌面接入与撤回

DSH 和 Codex 可使用用户级桌面接入。先核对配置、来源和范围。以下步骤与上面的离线预览独立。安装会修改这台电脑上的两个宿主配置，不能让两个不同实例同时接管同一组入口。

```sh
python3 -IB scripts/desktop.py --home "$home" plan
python3 -IB scripts/desktop.py --home "$home" install
python3 -IB scripts/desktop.py --home "$home" status
```

如需源码模式的 macOS 面板，安装后在同一源码目录构建。此模式的本机面板依赖源码路径，不带在线更新。运行时请保留源码目录、编译好的程序和状态目录。重复使用 `--workspace` 可以添加预览快捷入口，面板也能选择其他目录。这些选项只影响预览。

```sh
mkdir -p "$HOME/Applications"
python3 -IB scripts/build_desktop.py --home "$home" --workspace "$repo" --dest "$HOME/Applications/MemoryBridge.app"
```

在 [Codex 设置](https://developers.openai.com/codex/hooks/#review-and-trust-hooks) 中审核 `UserPromptSubmit` 和 `PostCompact` 的实际命令。DSH 在下次完整启动时加载插件。之后按平时的方式打开应用提问。服务按需启动，文件事件或轮询触发更新。只有原生宿主已经写入记忆后，其他宿主才有机会召回。OpenClaw 与 Hermes 需在对应应用接入 `adapters/` 或 `adapters/hermes/`，此安装器不修改它们的设置。

使用同一入口的 `pause`、`resume`、`remove` 可暂停、恢复或解除绑定。解除保留本地共享索引和原生资料。旧版单项目接入不会因创建新库而自动扩大范围。共享库关闭跨会话交接，避免把不同项目的同名分支接在一起。

## 中文、别名和预算

1. 索引保留中文相邻双字、常见完整短语、原始标识符、驼峰及下划线分词、数字和时间单位。规范化只用于检索，正文保持原样。
2. 从当前可见原文抽取显式别名、缩写和拼写变体。缩写需独立佐证，歧义映射停用。最多走一跳，来源失效后相关证据同步退出。共现只给当前查询提供辅助证据。
3. `projects[].retrieval` 支持 `classic`、`lexicon` 和默认的 `adaptive`。确定性匹配优先，口语查询再使用局部词频、条件、否定、枚举、标题和相邻证据。`projects[].aliases` 作用于整库。项目专属词表使用 `projects[].library.workspace_aliases`，键为工作区的规范绝对路径，值与 `aliases` 结构一致。仅在该工作区和同仓子目录检索本项目时扩展，遇到嵌套仓库边界停止。全局偏好和跨项目候选单独查询。
4. 跨语言查找可额外导入 [CC-CEDICT](https://www.mdbg.net/chinese/dictionary?page=cc-cedict) 本地 ZIP。词典单独获取，程序不附带词库，不下载文件。仅参考当前有效笔记中实际存在的英文词，翻译词不会单独作为事实注入。词库缺失时仍可使用原生模式。
5. `status` 的 `lexicon` 只显示工作区和词条计数。短语数量不是同义词数量。变化由来源增删改驱动，不依赖手写项目词表。

```sh
python3 -IB scripts/language.py --home "$home" --input /path/to/cedict.zip
```

导入器写入独立的 `language.sqlite`，拒绝覆盖已有文件。词库来源与许可见上游 CC-CEDICT 说明。共享库默认优先 144 token 以内的完整证据，单次上限 216，当前会话压缩周期累计 512。第二条只用于同一任务的独立补充。默认按 o200k_base 计量，模型的固定提示、工具定义和原生记忆另计。可配置其他计量方式。无相关内容、上下文已有、重复投递、冲突或超预算时允许返回空结果。相同请求重试可恢复响应，下一轮重新提问不会重复计费。压缩后根据宿主事件重新判断。

可选的 `deepseek_v4` 计量需要将[指定版本的分词文件](https://huggingface.co/deepseek-ai/DeepSeek-V4-Flash/blob/60d8d70770c6776ff598c94bb586a859a38244f1/tokenizer.json)以 `deepseek-v4.json` 为文件名保存在本机状态目录。

## 隐私与故障边界

SQLite 状态为本机明文。把状态目录设为 0700 并放在仓库和同步盘之外。只连接可信的原生资料。共享库的项目优先级是检索规则，不能替代保密隔离。不同安全边界请使用不同实例或来源范围。离线预览不会调用模型。实际接入后命中的少量原文会进入提问应用的模型上下文，远端模型可能收到这些片段。标记、内容指纹和近似检查能降低回流风险，大幅改写和原生压缩后的重复仍可能漏判。

本地管理可用 `status`、`review --project local`、`accept --project local ID` 和 `forget --project local ID`。审核和撤回作用于共享库，不改原生记忆。对业务有影响的结论仍需核对当前代码、版本和环境。
