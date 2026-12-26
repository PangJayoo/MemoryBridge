import { execFile } from "node:child_process";
import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";

// Only the native text and short known memory blocks cross the process boundary.
export function invoke(host, payload, config = {}) {
  const home =
    config.home ||
    process.env.MEMORYBRIDGE_HOME ||
    join(homedir(), ".memorybridge");
  const exe =
    config.executable ||
    process.env.MEMORYBRIDGE_BIN ||
    join(
      home,
      "bin",
      process.platform === "win32" ? "memorybridge.exe" : "memorybridge",
    );
  if (!isAbsolute(exe) || !isAbsolute(home) || !isAbsolute(payload.cwd ?? ""))
    return Promise.resolve({});
  return new Promise((resolve) => {
    const child = execFile(
      exe,
      ["--home", home, config.desktop ? "desktop-hook" : "hook", host],
      {
        timeout: config.desktop ? 1750 : 200,
        windowsHide: true,
        maxBuffer: 16384,
        shell: false,
      },
      (error, output) => {
        if (error) return resolve({});
        try {
          resolve(JSON.parse(output));
        } catch {
          resolve({});
        }
      },
    );
    child.stdin?.on("error", () => resolve({}));
    child.stdin?.end(JSON.stringify(payload));
  });
}

export function asText(content) {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((b) => b?.type === "text" && typeof b.text === "string")
    .map((b) => b.text)
    .join("\n");
}

// Submit only explicitly labelled status lines. The broker independently checks
// project opt-in, branch, disclosure policy and expiry.
export function handoffText(content) {
  return asText(content)
    .split(/\r?\n/)
    .map((s) => s.trim().replace(/^[-*+]\s+/, ""))
    .filter(
      (s) =>
        /^(已完成|待验证|待完成|下一步|Completed:|Next:)/u.test(s) &&
        s.length <= 130,
    )
    .slice(0, 2)
    .join("\n");
}
