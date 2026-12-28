import AppKit
import SwiftUI

let ocean = Color(red: 0.045, green: 0.52, blue: 0.49)
let violet = Color(red: 0.38, green: 0.39, blue: 0.81)
private let fg = Color(nsColor: .labelColor)
private let dim = Color(nsColor: .secondaryLabelColor)

struct Panel<Content: View>: View {
  @ViewBuilder var content: () -> Content
  var body: some View {
    content().padding(17).background(
      Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 15)
    )
    .overlay(
      RoundedRectangle(cornerRadius: 15).strokeBorder(Color.primary.opacity(0.08), lineWidth: 1))
  }
}

struct BridgeView: View {
  @ObservedObject var model: Model
  @State private var removing = false
  @State private var installing = false
  @State private var showInfo = false
  @Environment(\.colorScheme) var scheme
  var valid: Bool {
    !model.question.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
      && model.question.count <= 1000 && model.state?.active == true && !model.busy
  }
  func host(_ s: Snapshot, _ agent: String) -> some View {
    let cx = agent == "codex"
    let seen = (s.last[agent] ?? 0) > 0
    let tint = cx ? violet : ocean
    let ready = s.active && seen
    return HStack(spacing: 11) {
      Image(systemName: cx ? "chevron.left.forwardslash.chevron.right" : "text.bubble")
        .font(.system(size: 17, weight: .semibold))
        .foregroundStyle(tint)
        .frame(width: 38, height: 38)
        .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 11))
      VStack(alignment: .leading, spacing: 4) {
        HStack(spacing: 7) {
          Text(cx ? "Codex" : "DSH").font(.system(size: 15, weight: .semibold))
          if ready {
            Image(systemName: "checkmark.circle.fill").foregroundStyle(ocean).font(
              .system(size: 12))
          }
        }
        Text(s.signal(agent)).foregroundStyle(dim).font(.system(size: 12))
          .lineLimit(1).minimumScaleFactor(0.86)
      }
    }.frame(maxWidth: .infinity, alignment: .leading)
  }
  func section(_ s: Snapshot) -> some View {
    Panel {
      VStack(alignment: .leading, spacing: 15) {
        if s.offline == true {
          HStack(spacing: 16) {
            Label("\(s.lexicon?["workspaces"] ?? 0) 个项目", systemImage: "folder")
            Label("\(s.lexicon?["symbols"] ?? 0) 个标识符", systemImage: "number")
            Label("\(s.lexicon?["phrases"] ?? 0) 个中文候选短语", systemImage: "textformat")
            Spacer()
          }.font(.system(size: 13, weight: .medium))
        } else {
          HStack(spacing: 17) {
            host(s, "codex")
            Image(systemName: "arrow.left.arrow.right").foregroundStyle(.secondary)
            host(s, "dsh")
          }
        }
        Divider()
        HStack(spacing: 16) {
          Label(
            s.running || s.offline == true ? "\(s.facts) 条记忆" : "按需检索",
            systemImage: "square.stack.3d.up")
          Label(
            s.running || s.offline == true
              ? "\(s.healthy)/\(s.sources) 个来源正常" : "\(s.sources) 个已选来源",
            systemImage: "externaldrive")
          Spacer()
          Text("单轮 ≤ \(s.budget) · 会话 ≤ \(s.session) tokens")
            .monospacedDigit()
        }.font(.system(size: 12)).foregroundStyle(dim)
      }
    }
  }
  func advice(_ s: Snapshot) -> some View {
    HStack(alignment: .top, spacing: 9) {
      Image(systemName: "info.circle").foregroundStyle(ocean).padding(.top, 1)
      Group {
        if s.offline == true {
          Text("使用本地记忆快照。优先当前项目和通用偏好，其他项目仅在强相关时补充。")
        } else if !s.managed {
          Text("接入后，在项目中正常打开两个应用即可。索引仅保存在本机。")
        } else if !s.bound {
          Text("接入配置发生了变化。请先暂停并核对配置，其他条目会保留。")
        } else if !s.enabled {
          Text("共享已暂停。已有会话中的历史消息会保留，恢复后继续按需检索。")
        } else if s.running && (!s.synced || s.sources != s.healthy || s.conflicts + s.pending > 0)
        {
          Text("部分来源暂不可用或存在待核对记录。冲突 \(s.conflicts) 项，待确认 \(s.pending) 项。")
        } else if (s.last["codex"] ?? 0) == 0 || s.loaded == 0 {
          VStack(alignment: .leading, spacing: 4) {
            if (s.last["codex"] ?? 0) == 0 {
              Text("首次使用，在 Codex「设置 → Hooks」审核两项 MemoryBridge 钩子。")
            }
            if s.loaded == 0 { Text("DSH 正在等待加载。如果状态未更新，请完全退出并重新打开 DSH。") }
          }
        } else if s.library == true {
          Text("已启用共享库。优先当前项目和通用偏好，其他项目仅在强相关时补充。")
        } else {
          Text("仅在当前项目按需补充。两个应用继续各自保存原生记忆。")
        }
      }.fixedSize(horizontal: false, vertical: true)
      Spacer(minLength: 3)
      if s.offline != true && s.active && (s.last["codex"] ?? 0) == 0 {
        Button("打开设置") { NSWorkspace.shared.open(URL(string: "codex://settings")!) }
          .buttonStyle(.link).help("打开 Codex 设置，再选择 Hooks")
      }
    }.foregroundStyle(dim).font(.system(size: 12))
      .frame(maxWidth: .infinity, minHeight: 38, alignment: .leading)
      .padding(.horizontal, 3)
  }
  var preview: some View {
    Panel {
      VStack(alignment: .leading, spacing: 13) {
        HStack(spacing: 7) {
          Text("预览召回").font(.system(size: 16, weight: .semibold))
          if let paths = model.config.spaces, paths.count > 1 {
            Picker("项目", selection: $model.workspace) {
              let options = paths.contains(model.workspace) ? paths : paths + [model.workspace]
              ForEach(options, id: \.self) { path in
                Text(URL(fileURLWithPath: path).lastPathComponent).tag(path)
              }
            }.labelsHidden().frame(maxWidth: 205).help(model.workspace)
              .onChange(of: model.workspace) { model.preview = nil }
          }
          if model.state?.library == true && model.config.offline != true {
            Button {
              let panel = NSOpenPanel()
              panel.canChooseFiles = false
              panel.canChooseDirectories = true
              panel.directoryURL = URL(fileURLWithPath: model.state?.root ?? "")
              if panel.runModal() == .OK, let url = panel.url {
                model.workspace = url.path
                model.preview = nil
              }
            } label: {
              Label("选择预览目录", systemImage: "folder.badge.plus").labelStyle(.iconOnly)
            }.help("选择其他预览目录")
          }
          Spacer()
          Text("提问应用").foregroundStyle(dim).font(.system(size: 12))
          Picker("", selection: $model.agent) {
            Text("Codex").tag("codex")
            Text("DSH").tag("dsh")
          }.labelsHidden().pickerStyle(.segmented).frame(width: 153)
            .onChange(of: model.agent) {
              model.preview = nil
            }
        }
        HStack(spacing: 10) {
          HStack(spacing: 9) {
            Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
            TextField("输入你想在项目里问的问题", text: $model.question)
              .textFieldStyle(.plain).onSubmit { if valid { model.run("preview") } }
              .onChange(of: model.question) { model.preview = nil }
            if !model.question.isEmpty {
              Button(action: { model.question = "" }) {
                Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary)
              }
              .buttonStyle(.plain).help("清空")
            } else if let example = model.config.samples[model.agent] {
              Button("试用示例") {
                model.question = example
                model.run("preview")
              }.disabled(model.busy).buttonStyle(.link).font(.system(size: 12))
            }
          }.padding(.horizontal, 11).frame(height: 37).background(
            Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 10))
          Button("预览") { model.run("preview") }.buttonStyle(.borderedProminent).controlSize(.large)
            .disabled(!valid)
        }
        if let p = model.preview {
          VStack(alignment: .leading, spacing: 6) {
            HStack {
              Text(p.text.isEmpty ? "未注入" : p.source)
                .fontWeight(.medium)
              Spacer()
              Text("+\(p.tokens) tokens").monospacedDigit().fontWeight(.semibold).foregroundStyle(
                ocean)
            }.font(.system(size: 12))
            ScrollView {
              Text(p.content).font(.system(size: 13)).lineSpacing(3)
                .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
          }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else {
          VStack(spacing: 8) {
            Image(systemName: "text.magnifyingglass").font(.system(size: 24, weight: .light))
            Text(model.question.count > 1000 ? "问题请限制在 1000 个字符以内" : "按新会话预览，查看会补充的记忆和 token 用量")
              .font(.system(size: 12))
          }.foregroundStyle(dim).frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        Divider()
        Label("仅在本机检索，无模型调用，不写入会话。", systemImage: "lock").font(.system(size: 12)).foregroundStyle(
          .secondary)
      }
    }.disabled(model.state?.active != true)
  }
  var dashboard: some View {
    VStack(alignment: .leading, spacing: 14) {
      HStack(spacing: 12) {
        Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 55, height: 55)
        VStack(alignment: .leading, spacing: 4) {
          Text("MemoryBridge").font(.system(size: 23, weight: .bold, design: .rounded))
          HStack(spacing: 8) {
            Text(model.config.title).foregroundStyle(dim)
              .help(model.state?.root ?? "")
            if let s = model.state {
              Circle().fill(s.active ? ocean : .secondary).frame(width: 6, height: 6)
              Text(s.phase).foregroundStyle(s.active ? ocean : dim)
            }
          }.font(.system(size: 12, weight: .medium))
        }
        Spacer()
        if model.config.canUpdate {
          Button { model.openUpdates() } label: {
            HStack(spacing: 5) {
              if let badge = model.updateBadge {
                Text(badge).font(.system(size: 11, weight: .medium))
                  .foregroundStyle(model.updatePhase == "rolled_back" ? Color.orange : ocean)
              }
              Image(systemName: "gearshape").frame(width: 26, height: 26)
            }
          }.buttonStyle(.plain).help("软件更新与设置").accessibilityLabel("软件更新与设置")
        }
        if model.busy {
          ProgressView().controlSize(.small)
        } else {
          Button(action: { model.run() }) {
            Image(systemName: "arrow.clockwise").frame(width: 26, height: 26)
          }
          .buttonStyle(.plain).help("刷新状态").keyboardShortcut("r")
            .disabled(model.installingUpdate)
        }
        if let s = model.state, s.offline != true {
          if s.managed {
            Button(action: { model.run(s.enabled ? "pause" : "resume") }) {
              Label(
                s.enabled ? "暂停共享" : "恢复共享", systemImage: s.enabled ? "pause.fill" : "play.fill")
            }.controlSize(.large).disabled(model.busy || model.installingUpdate || (!s.bound && !s.enabled))
          } else {
            Button("接入桌面版") { installing = true }.buttonStyle(.borderedProminent).controlSize(
              .large
            ).disabled(model.busy || model.installingUpdate)
          }
        }
      }
      if let s = model.state {
        section(s)
        advice(s)
        preview.disabled(model.installingUpdate)
      } else {
        Spacer()
      }
      HStack {
        Button("使用说明") { showInfo = true }.buttonStyle(.link)
        Spacer()
        Text(model.notice).foregroundStyle(.secondary)
        Spacer()
        if model.state?.managed == true {
          Button("解除接入") { removing = true }.buttonStyle(.plain).foregroundStyle(.secondary)
            .disabled(model.busy || model.installingUpdate)
        }
      }.font(.system(size: 12)).padding(.horizontal, 2)
    }
  }
  var body: some View {
    Group {
      if model.showUpdates && model.config.canUpdate {
        UpdateView(model: model)
      } else {
        dashboard
      }
    }
    .padding(.horizontal, 24).padding(.top, 17).padding(.bottom, 20)
    .frame(minWidth: 638, idealWidth: 660, minHeight: 550, idealHeight: 586)
    .background(Color(nsColor: .windowBackgroundColor))
    .tint(scheme == .dark ? Color(red: 0.27, green: 0.77, blue: 0.72) : ocean)
    .alert("解除两个桌面应用的接入？", isPresented: $removing) {
      Button("取消", role: .cancel) {}
      Button("解除接入", role: .destructive) { model.run("remove") }
    } message: {
      Text("停止共享，只撤回 MemoryBridge 添加的钩子和插件。保留本地索引和原生记忆。下次打开两个应用时生效。")
    }
    .alert("为 \(model.config.title) 接入桌面版？", isPresented: $installing) {
      Button("取消", role: .cancel) {}
      Button("接入") { model.run("install") }
    } message: {
      Text(
        model.state?.library == true
          ? "添加 DSH 桌面插件和 Codex 用户级钩子。在所选范围内检索共享库，命中内容会进入提问应用的上下文。Codex 钩子由你审核。"
          : "添加 DSH 桌面插件和 Codex 用户级钩子，按当前共享范围检索。原生记忆保持只读，Codex 钩子由你审核。")
    }
    .alert("使用说明", isPresented: $showInfo) {
      Button("知道了") {}
    } message: {
      if model.config.offline == true {
        Text("选择项目和提问应用，输入问题即可查看另一端的历史原文及新增 token。每次按新会话估算。预览只读隔离索引，不连接真实会话，不登记桌面钩子。")
      } else {
        Text(
          "项目目录\n\(model.state?.root ?? "")\n\n1. 在 Codex 的「设置 → Hooks」或输入框的 Review hooks 中，核对 MemoryBridge 的 UserPromptSubmit 和 PostCompact 两项。\n\n2. DSH 会自动加载插件。如果一直显示未加载，再完全退出并打开 DSH。日常直接在项目里提问即可。\n\n3. 预览按新会话计算。真实会话还会排除已显示过的记录。共享内容会进入提问应用的模型上下文。\n\n关闭本窗口不影响共享。需要临时停用时点「暂停共享」。"
        )
      }
    }
    .alert(
      "操作未完成",
      isPresented: Binding(get: { model.failure != nil }, set: { if !$0 { model.failure = nil } })
    ) {
      Button("知道了") {}
    } message: {
      Text(model.failure ?? "")
    }
  }
}
