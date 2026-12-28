import SwiftUI

struct UpdateView: View {
  @ObservedObject var model: Model
  private var status: UpdateStatus? { model.updateStatus }
  private var phase: String { model.updatePhase }
  private var latest: String? {
    guard let latest = status?.latest, !latest.isEmpty else { return nil }
    return latest
  }
  private var pending: Bool { ["available", "ready", "waiting"].contains(phase) }
  private var warning: Bool { ["rolled_back", "error"].contains(phase) }
  private var working: Bool { model.updateInFlight || status == nil && model.updateError == nil }

  private var heading: String {
    switch phase {
    case "checking": return "正在检查更新"
    case "downloading": return "正在下载并验证更新包"
    case "installing": return "正在安装更新"
    case "reopening": return "正在重新打开面板"
    case "reopen": return "更新已完成，请重新打开面板"
    case "available": return "发现新版本"
    case "ready": return "更新已下载"
    case "waiting": return "等待空闲时安装"
    case "current": return "已是最新版本"
    case "installed": return "更新已完成"
    case "rolled_back": return "升级未通过自检，已回退"
    case "error": return "更新操作未完成"
    case "saving": return "正在保存设置"
    default:
      if model.updateAction == "tick" { return "正在检查更新" }
      return working ? "正在读取版本信息" : "检查可用版本"
    }
  }

  private var symbol: String {
    if warning {
      return phase == "rolled_back" ? "arrow.uturn.backward" : "exclamationmark.triangle"
    }
    if pending { return phase == "available" ? "arrow.down.to.line" : "shippingbox" }
    if ["installed", "current", "reopen"].contains(phase) { return "checkmark" }
    return "arrow.triangle.2.circlepath"
  }

  private var detail: String {
    if let message = model.updateError { return message }
    if phase == "reopen" { return "共享服务已更新。重新打开面板即可使用新版本。" }
    if phase == "installing" { return "正在替换程序并检查共享服务，请稍候。" }
    if phase == "checking" || phase == "downloading" { return "你可以返回主面板继续使用共享功能。" }
    if let message = status?.message, !message.isEmpty { return message }
    if pending { return "安装完成后会自动重新打开面板。" }
    if phase == "error" { return "请稍后重试。" }
    if phase == "rolled_back" { return "当前继续使用之前的版本。" }
    return "检查正式版本，只有可用的更新才会显示在这里。"
  }

  @ViewBuilder private var action: some View {
    if working {
      ProgressView().controlSize(.small)
    } else if model.needsReopen {
      Button("重新打开") { model.reopenPanel() }
        .buttonStyle(.borderedProminent).controlSize(.large)
    } else if pending {
      let download = phase == "available"
      Button(download ? "下载并更新" : "立即安装") {
        model.runUpdate(download ? "download" : "install", installAfter: download)
      }.buttonStyle(.borderedProminent).controlSize(.large).disabled(model.busy)
    }
  }

  private var versionPanel: some View {
    Panel {
      VStack(alignment: .leading, spacing: 12) {
        HStack(spacing: 12) {
          Image(systemName: symbol).font(.system(size: 21, weight: .medium))
            .foregroundStyle(warning ? Color.orange : ocean)
            .frame(width: 44, height: 44)
            .background(
              (warning ? Color.orange : ocean).opacity(0.11), in: RoundedRectangle(cornerRadius: 13)
            )
          VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
              Text(heading).font(.system(size: 16, weight: .semibold))
              if let latest, pending {
                Text(verbatim: latest).font(.system(size: 12, weight: .semibold))
                  .monospacedDigit().foregroundStyle(ocean).padding(.horizontal, 8).padding(
                    .vertical, 3
                  )
                  .background(ocean.opacity(0.1), in: Capsule())
              }
            }
            Text(verbatim: detail).font(.system(size: 12)).foregroundStyle(.secondary)
              .lineLimit(2).help(detail)
          }
          Spacer(minLength: 4)
          action
        }
        if ["checking", "downloading", "installing", "reopening"].contains(phase) {
          ProgressView().progressViewStyle(.linear)
        }
        Divider()
        if let notes = status?.notes,
          !notes.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
          pending || warning || phase == "installed" || phase == "reopen"
        {
          ScrollView {
            Text(verbatim: notes).font(.system(size: 13)).lineSpacing(3)
              .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
          }.frame(maxHeight: .infinity)
        } else {
          Spacer(minLength: 0)
        }
        HStack {
          if let checked = status?.lastCheck, checked > 0, checked < 100_000_000_000 {
            Text("上次检查  " + Snapshot.date(Int(checked)))
          } else {
            Text("尚未检查")
          }
          Spacer()
          if phase == "available" && !working {
            Button("只下载，稍后安装") { model.runUpdate("download") }.buttonStyle(.link)
          }
        }.foregroundStyle(.secondary).font(.system(size: 12))
      }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
  }

  private func preference(_ key: WritableKeyPath<UpdatePreferences, Bool>) -> Binding<Bool> {
    Binding(
      get: { status?.preferences[keyPath: key] ?? false },
      set: { value in
        guard var prefs = status?.preferences else { return }
        prefs[keyPath: key] = value
        if !prefs.autoCheck { prefs.autoDownload = false }
        if !prefs.autoDownload { prefs.autoInstall = false }
        model.runUpdate("preferences", preferences: prefs)
      })
  }

  private func row(
    _ icon: String, _ title: String, _ note: String, _ key: WritableKeyPath<UpdatePreferences, Bool>
  ) -> some View {
    HStack(spacing: 12) {
      Image(systemName: icon).font(.system(size: 15, weight: .medium)).foregroundStyle(violet)
        .frame(width: 27)
      VStack(alignment: .leading, spacing: 3) {
        Text(title).font(.system(size: 13, weight: .medium))
        Text(note).font(.system(size: 12)).foregroundStyle(.secondary)
      }
      Spacer()
      Toggle(title, isOn: preference(key)).labelsHidden().toggleStyle(.switch).controlSize(.small)
    }.frame(maxWidth: .infinity)
  }

  var body: some View {
    VStack(alignment: .leading, spacing: 14) {
      HStack(spacing: 12) {
        Button {
          model.showUpdates = false
        } label: {
          Label("返回主面板", systemImage: "chevron.left").labelStyle(.iconOnly)
            .frame(width: 24, height: 32)
        }.buttonStyle(.plain).help("返回主面板").keyboardShortcut(.cancelAction)
        VStack(alignment: .leading, spacing: 4) {
          Text("软件更新").font(.system(size: 21, weight: .semibold))
          Text("MemoryBridge  ·  当前版本 " + (status?.version ?? model.panelVersion ?? "—"))
            .font(.system(size: 12)).foregroundStyle(.secondary)
        }
        Spacer()
        Button("检查更新") { model.runUpdate("check") }.controlSize(.large)
          .disabled(working || model.needsReopen)
      }.frame(height: 55)
      versionPanel
      Panel {
        VStack(alignment: .leading, spacing: 11) {
          row("clock", "自动检查更新", "面板或共享服务运行时，每天检查一次。", \.autoCheck)
          Divider()
          row("arrow.down.circle", "自动下载更新", "发现新版本时在后台下载并验证。", \.autoDownload)
            .disabled(status?.preferences.autoCheck != true)
          Divider()
          row("moon", "空闲时自动安装", "等待共享服务空闲后再安装已下载的版本。", \.autoInstall)
            .disabled(
              status?.preferences.autoCheck != true || status?.preferences.autoDownload != true)
        }
      }.disabled(working || status == nil || model.needsReopen)
      Label("更新包经过签名验证。记忆、项目词表和配置保留在本机。", systemImage: "lock.shield")
        .font(.system(size: 12)).foregroundStyle(.secondary).padding(.horizontal, 3)
    }
  }
}
