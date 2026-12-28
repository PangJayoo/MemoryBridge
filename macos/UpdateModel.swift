import AppKit
import SwiftUI

struct UpdatePreferences: Encodable {
  var autoCheck: Bool
  var autoDownload: Bool
  var autoInstall: Bool
}

struct UpdateStatus: Decodable {
  let version: String
  let latest, phase, notes, message: String?
  let lastCheck: Double?
  let autoCheck, autoDownload, autoInstall: Bool?

  var preferences: UpdatePreferences {
    UpdatePreferences(
      autoCheck: autoCheck ?? true, autoDownload: autoDownload ?? true,
      autoInstall: autoInstall ?? false)
  }
}

extension Model {
  var needsReopen: Bool {
    guard let panelVersion, let installed = updateStatus?.version, !installed.isEmpty else {
      return false
    }
    return installed != panelVersion
  }

  var installingUpdate: Bool {
    updateAction == "install" || updateAction == "reopen" || updateStatus?.phase == "installing"
  }

  var updatePhase: String {
    if updateAction == "reopen" { return "reopening" }
    if needsReopen { return "reopen" }
    if let action = updateAction {
      switch action {
      case "check": return "checking"
      case "download": return "downloading"
      case "install": return "installing"
      case "preferences": return "saving"
      default: break
      }
    }
    if updateError != nil { return "error" }
    return updateStatus?.phase ?? "idle"
  }

  var updateInFlight: Bool {
    updateAction != nil || ["installing", "checking", "downloading"].contains(updatePhase)
  }

  var updateBadge: String? {
    switch updatePhase {
    case "reopen": return "需重开"
    case "available": return "新版本"
    case "ready": return "可安装"
    case "waiting": return "待安装"
    case "rolled_back": return "已回退"
    case "installing": return "安装中"
    default: return nil
    }
  }

  func openUpdates(check: Bool = false) {
    guard config.canUpdate else { return }
    showUpdates = true
    if check && !needsReopen { runUpdate("check") } else { refreshUpdate() }
  }

  func refreshUpdate(startup: Bool = false) {
    guard config.canUpdate, !readingUpdate, updateAction == nil else { return }
    readingUpdate = true
    let current = updateRevision
    let settings = config
    Task {
      defer { readingUpdate = false }
      do {
        let result = try await Task.detached(priority: .utility) {
          try settings.update("status")
        }.value
        guard current == updateRevision else { return }
        let first = updateStatus == nil
        updateStatus = result
        if first { updateError = nil }
        if startup && !needsReopen { runUpdate("tick") }
      } catch {
        if current == updateRevision {
          updateError = error.localizedDescription
        }
      }
    }
  }

  func runUpdate(
    _ command: String, preferences: UpdatePreferences? = nil, installAfter: Bool = false
  ) {
    guard config.canUpdate, !updateInFlight, !needsReopen else { return }
    if command == "install" && busy { return }
    updateRevision += 1
    updateAction = command
    updateError = nil
    let settings = config
    Task {
      do {
        let result = try await Task.detached(priority: .utility) {
          try settings.update(command, preferences: preferences)
        }.value
        updateStatus = result
        updateAction = nil
        if command == "download" && installAfter && result.phase == "ready" {
          runUpdate("install")
        } else if command == "install" && result.phase == "installed" && needsReopen {
          reopenPanel()
        } else if result.phase == "rolled_back" || result.phase == "installed" {
          run()
        }
      } catch {
        updateAction = nil
        updateError = error.localizedDescription
      }
    }
  }

  func reopenPanel() {
    guard needsReopen, updateAction == nil else { return }
    updateAction = "reopen"
    let config = NSWorkspace.OpenConfiguration()
    config.createsNewApplicationInstance = true
    config.activates = true
    NSWorkspace.shared.openApplication(at: panelURL, configuration: config) { app, error in
      Task { @MainActor in
        if error == nil, let app, app.processIdentifier != ProcessInfo.processInfo.processIdentifier
        {
          NSApp.terminate(nil)
        } else {
          self.updateAction = nil
          self.updateError = "请退出并重新打开 MemoryBridge。"
        }
      }
    }
  }
}
