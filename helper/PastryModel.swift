// PastryModel: the only Swift left in Pastry. Apple's on-device model (FoundationModels) has no C / Objective-C API,
// so the Rust app runs this tiny helper on demand (never while smart suggestions are off).
//   PastryModel --status   prints the model status line; exit 0 when the model is ready
//   PastryModel            reads a prompt on stdin, prints the model's reply ("3, 1, 7"); exit 1 on failure
import Foundation
#if canImport(FoundationModels)
import FoundationModels
#endif

func status() -> (Bool, String) {
    #if canImport(FoundationModels)
    if #available(macOS 26, *) {
        switch SystemLanguageModel.default.availability {
        case .available: return (true, "On-device model ready. Picks are refined by Apple Intelligence; nothing leaves this Mac.")
        case .unavailable(let why): return (false, "On-device model unavailable (\(why)). Using quick ranking by app and content type.")
        @unknown default: return (false, "On-device model status unknown. Using quick ranking.")
        }
    }
    #endif
    return (false, "On-device model needs macOS 26 or later. Using quick ranking by app and content type.")
}

if CommandLine.arguments.contains("--status") {
    let (ok, text) = status()
    print(text)
    exit(ok ? 0 : 1)
}

let input = String(decoding: FileHandle.standardInput.readDataToEndOfFile(), as: UTF8.self)
#if canImport(FoundationModels)
if #available(macOS 26, *), status().0 {
    let done = DispatchSemaphore(value: 0)
    var reply: String?
    Task {
        let session = LanguageModelSession(instructions: "Pick the 3 clipboard items the user most likely wants to paste into the given app. Reply with only the 3 item numbers, comma separated, best first.")
        reply = try? await session.respond(to: input).content
        done.signal()
    }
    done.wait()   // the app enforces the time limit (2.5 s) and kills us if needed
    if let r = reply { print(r); exit(0) }
}
#endif
exit(1)
