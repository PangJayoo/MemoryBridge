import CryptoKit
import Foundation
import Darwin

// Sparkle 2 sign_update detached signatures cover the exact bytes.
let args = CommandLine.arguments
guard args.count == 5, args[1] == "verify",
      let raw = Data(base64Encoded: args[2]), raw.count == 32,
      let sig = Data(base64Encoded: args[3]), sig.count == 64,
      let publicKey = try? Curve25519.Signing.PublicKey(rawRepresentation: raw),
      let payload = try? Data(contentsOf: URL(fileURLWithPath: args[4])),
      publicKey.isValidSignature(sig, for: payload) else {
  exit(1)
}
