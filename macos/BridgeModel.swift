import AppKit
import SwiftUI

struct Settings: Decodable {
  let root: String
  let home: String
  let title: String
  let samples: [String: String]
  let spaces: [String]?
  let offline: Bool?

  static func read() throws -> Self {
    guard let file = Bundle.main.url(forResource: "Bridge", withExtension: "json") else {
      throw Issue("未找到接入设置")
    }
    return try JSONDecoder().decode(Self.self, from: Data(contentsOf: file))
  }

  func request(
    _ action: String, _ agent: String = "codex", _ text: String = "", _ workspace: String? = nil
  ) throws -> Data {
    if offline == true && !["preview", "status"].contains(action) { throw Issue("当前为离线预览。") }
    let task = Process()
    let output = Pipe()
    let input = Pipe()
    task.executableURL = URL(fileURLWithPath: "/usr/bin/python3")
    task.arguments =
      ["-IB", root + "/scripts/desktop.py", "--home", home, action]
      + (action == "preview" ? ["--agent", agent] : [])
    if offline == true { task.arguments?.append("--offline") }
    if action == "preview", let path = workspace ?? spaces?.first, !path.isEmpty {
      task.arguments?.append(contentsOf: ["--cwd", path])
    }
    task.currentDirectoryURL = URL(fileURLWithPath: root)
    task.environment = [
      "HOME": FileManager.default.homeDirectoryForCurrentUser.path,
      "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8",
      "TMPDIR": NSTemporaryDirectory(),
    ]
    task.standardInput = input
    task.standardOutput = output
    task.standardError = FileHandle.nullDevice
    try task.run()
    if !text.isEmpty && action == "preview" {
      try? input.fileHandleForWriting.write(contentsOf: Data(text.utf8))
    }
    try? input.fileHandleForWriting.close()
    let data = output.fileHandleForReading.readDataToEndOfFile()
    task.waitUntilExit()
    guard task.terminationStatus == 0 else {
      if let message = try? JSONDecoder().decode([String: String].self, from: data)["error"] {
        throw Issue(message)
      }
      throw Issue("无法读取接入配置，请确认 MemoryBridge 文件夹仍在原处。")
    }
    return data
  }
}

struct Issue: LocalizedError {
  let message: String
  init(_ text: String) { message = text }
  var errorDescription: String? { message }
}

struct Snapshot: Decodable {
  let library, offline: Bool?
  let lexicon: [String: Int]?
  let enabled, running, synced, managed, codex, dsh: Bool
  let last: [String: Int]
  let loaded, facts, healthy, sources, budget, session, conflicts, pending: Int
  let root: String
  var bound: Bool { managed && codex && dsh }
  var active: Bool { offline == true ? synced : bound && enabled }
  var phase: String {
    if offline == true { return synced ? "离线预览" : "索引待更新" }
    if !managed { return "未接入" }
    if !bound { return "请检查配置" }
    if !enabled { return "已暂停" }
    if !running { return "按需启动" }
    if !synced || healthy != sources { return "检查来源" }
    return (last["codex"] ?? 0) > 0 && (last["dsh"] ?? 0) > 0 ? "双向已触发" : "索引已就绪"
  }
  func signal(_ agent: String) -> String {
    if offline == true { return "使用本地快照" }
    let cx = agent == "codex"
    if !(cx ? codex : dsh) { return "未登记" }
    if !enabled { return "共享已暂停" }
    if let t = last[agent], t > 0 {
      return "上次触发  " + Self.date(t)
    }
    return cx ? "已登记，等待首次触发" : (loaded > 0 ? "已加载，等待首次提问" : "已登记，下次启动时加载")
  }
  static func date(_ seconds: Int) -> String {
    let fmt = DateFormatter()
    fmt.locale = Locale(identifier: "zh_CN")
    fmt.dateFormat = "M 月 d 日 HH:mm"
    return fmt.string(from: Date(timeIntervalSince1970: Double(seconds)))
  }
}

struct Preview: Decodable {
  let text, reason: String
  let tokens: Int
  var source: String {
    let names = [
      ("dsh", "DSH"), ("codex", "Codex"), ("openclaw", "OpenClaw"), ("hermes", "Hermes"),
    ]
    let sources = names.compactMap { text.contains("[MB:\($0.0):") ? $0.1 : nil }
    return sources.isEmpty ? "历史资料" : "来自 " + sources.joined(separator: "、")
  }
  var content: String {
    if text.isEmpty {
      if reason == "budget" { return "匹配到的完整记忆超过本轮预算，未注入。" }
      if reason == "unavailable_or_denied" { return "服务暂时不可用，请刷新状态后重试。" }
      return "没有需要补充的记忆，这个问题不会增加上下文。"
    }
    return text.replacingOccurrences(of: "历史资料，仅供参考。\n", with: "")
  }
}

@MainActor final class Model: ObservableObject {
  let config: Settings
  @Published var state: Snapshot?
  @Published var question = ""
  @Published var agent = "codex"
  @Published var workspace = ""
  @Published var preview: Preview?
  @Published var busy = false
  @Published var failure: String?
  @Published var notice = ""
  init(_ config: Settings) {
    self.config = config
    workspace = config.spaces?.first ?? ""
  }
  func run(_ command: String = "status") {
    guard !busy else { return }
    busy = true
    failure = nil
    let c = config
    let a = agent
    let q = question
    let directory = workspace
    if command != "status" {
      preview = nil
      notice = ""
    }
    Task {
      defer { busy = false }
      do {
        let (snap, p) = try await Task.detached(priority: .userInitiated) {
          let decoder = JSONDecoder()
          var result: Preview?
          if command == "preview" {
            result = try decoder.decode(Preview.self, from: c.request(command, a, q, directory))
          }
          let json = try c.request(command == "preview" ? "status" : command)
          return (try decoder.decode(Snapshot.self, from: json), result)
        }.value
        state = snap
        if !snap.active { preview = nil }
        if command == "preview" && agent == a && question == q && workspace == directory {
          preview = p
        }
        switch command {
        case "pause": notice = "已暂停，原生记忆继续工作。"
        case "resume": notice = "已恢复，下次提问时自动检索。"
        case "remove": notice = "已解除，保留本地索引。"
        case "install": notice = "已登记，请在两个应用中完成首次加载。"
        default: break
        }
      } catch { failure = error.localizedDescription }
    }
  }
}
