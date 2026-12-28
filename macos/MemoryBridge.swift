import AppKit
import SwiftUI

func iconPNG(_ side: Int) -> Data {
  let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: side, pixelsHigh: side, bitsPerSample: 8, samplesPerPixel: 4,
    hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
  NSGraphicsContext.saveGraphicsState()
  let context = NSGraphicsContext(bitmapImageRep: rep)!
  NSGraphicsContext.current = context
  let c = context.cgContext
  let unit = CGFloat(side) / 1024
  c.scaleBy(x: unit, y: unit)
  let shape = NSBezierPath(
    roundedRect: NSRect(x: 84, y: 84, width: 856, height: 856), xRadius: 201, yRadius: 201)
  NSGradient(colors: [
    NSColor(srgbRed: 0.29, green: 0.34, blue: 0.82, alpha: 1),
    NSColor(srgbRed: 0.09, green: 0.45, blue: 0.64, alpha: 1),
    NSColor(srgbRed: 0.02, green: 0.70, blue: 0.61, alpha: 1),
  ])!.draw(in: shape, angle: 48)
  c.setLineCap(.round)
  c.setLineJoin(.round)
  func span(_ color: NSColor, _ y: CGFloat, _ sign: CGFloat) {
    c.setStrokeColor(color.cgColor)
    c.setLineWidth(63)
    c.move(to: CGPoint(x: 260, y: y))
    c.addCurve(
      to: CGPoint(x: 764, y: y), control1: CGPoint(x: 341, y: y + sign * 198),
      control2: CGPoint(x: 683, y: y + sign * 198))
    c.strokePath()
    c.setFillColor(color.cgColor)
    for x: CGFloat in [260, 764] {
      c.fillEllipse(in: CGRect(x: x - 53, y: y - 53, width: 106, height: 106))
    }
  }
  span(.white, 560, 1)
  span(NSColor(srgbRed: 0.67, green: 1, blue: 0.92, alpha: 1), 464, -1)
  c.setFillColor(NSColor.white.cgColor)
  c.fillEllipse(in: CGRect(x: 458, y: 458, width: 108, height: 108))
  NSGraphicsContext.restoreGraphicsState()
  return rep.representation(using: .png, properties: [:])!
}

@MainActor final class Delegate: NSObject, NSApplicationDelegate {
  var window: NSWindow!
  var model: Model!
  func applicationDidFinishLaunching(_ notification: Notification) {
    let app = NSApplication.shared
    let args = CommandLine.arguments
    let capture = args.count >= 3 && args[1] == "--capture"
    do {
      let settings = try Settings.read()
      model = Model(settings)
      window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 660, height: 586),
        styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
        backing: .buffered, defer: false)
      window.isReleasedWhenClosed = false
      window.title = "MemoryBridge"
      window.titleVisibility = .hidden
      window.titlebarAppearsTransparent = true
      window.isMovableByWindowBackground = true
      let view = NSHostingView(rootView: BridgeView(model: model))
      window.contentView = view
      window.contentMinSize = NSSize(width: 638, height: 550)
      window.setContentSize(NSSize(width: 660, height: 610))
      window.center()
      if capture {
        let j = JSONDecoder()
        let snap = try j.decode(Snapshot.self, from: settings.request("status"))
        model.state = snap
        if settings.canUpdate {
          model.updateStatus = try settings.update("status")
          model.showUpdates = args.contains("--updates")
        }
        if args.contains("--dark") { window.appearance = NSAppearance(named: .darkAqua) }
        if args.contains("--light") { window.appearance = NSAppearance(named: .aqua) }
        if args.contains("--example") && snap.active {
          model.question = settings.samples["codex"] ?? ""
          model.preview = try j.decode(
            Preview.self, from: settings.request("preview", "codex", model.question))
        }
        if args.contains("--small") { window.setContentSize(NSSize(width: 638, height: 550)) }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
          view.layoutSubtreeIfNeeded()
          guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { exit(3) }
          view.cacheDisplay(in: view.bounds, to: rep)
          guard let image = rep.representation(using: .png, properties: [:]) else { exit(3) }
          do {
            try image.write(to: URL(fileURLWithPath: args[2]), options: .withoutOverwriting)
          } catch { exit(4) }
          exit(0)
        }
        return
      }
      configureMenu()
      window.makeKeyAndOrderFront(nil)
      app.activate(ignoringOtherApps: true)
      model.run()
      if settings.canUpdate {
        model.refreshUpdate(startup: true)
        Task { [weak model] in
          while !Task.isCancelled, let model {
            do { try await Task.sleep(nanoseconds: model.showUpdates ? 6_000_000_000 : 45_000_000_000) }
            catch { return }
            if NSApp.isActive { model.refreshUpdate() }
          }
        }
      }
    } catch {
      if capture {
        print(error.localizedDescription)
        exit(2)
      }
      NSAlert(error: error).runModal()
      app.terminate(nil)
    }
  }
  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
  func applicationDidBecomeActive(_ notification: Notification) {
    if model?.state != nil && !CommandLine.arguments.contains("--capture") {
      model.run()
      model.refreshUpdate()
    }
  }
  @objc private func openUpdates(_ sender: Any?) { model.openUpdates() }
  @objc private func checkUpdates(_ sender: Any?) { model.openUpdates(check: true) }
  private func configureMenu() {
    let menu = NSMenu()
    let app = NSMenu(title: "MemoryBridge")
    app.addItem(
      withTitle: "关于 MemoryBridge",
      action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
    if model.config.canUpdate {
      app.addItem(withTitle: "检查更新…", action: #selector(checkUpdates(_:)), keyEquivalent: "")
        .target = self
      app.addItem(withTitle: "更新设置…", action: #selector(openUpdates(_:)), keyEquivalent: ",")
        .target = self
    }
    app.addItem(.separator())
    app.addItem(
      withTitle: "关闭控制面板", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
    let edit = NSMenu(title: "编辑")
    for (title, action, key) in [
      ("撤销", "undo:", "z"), ("剪切", "cut:", "x"), ("复制", "copy:", "c"), ("粘贴", "paste:", "v"),
      ("全选", "selectAll:", "a"),
    ] {
      edit.addItem(withTitle: title, action: Selector(action), keyEquivalent: key)
    }
    let window = NSMenu(title: "窗口")
    window.addItem(
      withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
    window.addItem(
      withTitle: "关闭", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
    for p in [app, edit, window] {
      let item = NSMenuItem()
      item.submenu = p
      menu.addItem(item)
    }
    NSApp.mainMenu = menu
  }
}

@main enum MemoryBridge {
  @MainActor static func main() throws {
    let args = CommandLine.arguments
    if args.count == 3 && args[1] == "--icons" {
      let dir = URL(fileURLWithPath: args[2])
      for n in [16, 32, 128, 256, 512] {
        for scale in [1, 2] {
          let name = "icon_\(n)x\(n)" + (scale == 2 ? "@2x" : "") + ".png"
          try iconPNG(n * scale).write(
            to: dir.appendingPathComponent(name), options: .withoutOverwriting)
        }
      }
      return
    }
    if args.count == 2 && args[1] == "--smoke" {
      let config = try Settings.read()
      let state = try JSONDecoder().decode(Snapshot.self, from: config.request("status"))
      print(config.title, state.phase, state.signal("codex"), state.signal("dsh"))
      return
    }
    let app = NSApplication.shared
    let delegate = Delegate()
    app.setActivationPolicy(args.contains("--capture") ? .accessory : .regular)
    app.delegate = delegate
    app.run()
    withExtendedLifetime(delegate) {}
  }
}
