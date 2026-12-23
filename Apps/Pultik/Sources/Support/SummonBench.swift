#if DEBUG
import AppKit
import QuartzCore

/// Debug-only: what a summon costs, from the call the hotkey makes (`panel-drive.sh summon-bench`).
/// Cold rounds drop the hosting tree first, warm ones reopen it. `frameMs`: the panel's frame is
/// with the window server. `fieldMs`: the search field holds the keys. `keyMs`: the longest a key
/// typed in the quarter second behind the hotkey waits for the main thread; `laterMs`: the same in
/// the rest of the first second. The panel never takes the keyboard here, so `makeKey` is not in
/// the figures.
@MainActor
enum SummonBench {
    private struct Round {
        let frameMs, fieldMs, keyMs, laterMs: Double
    }

    /// `spec`: the rounds of each series, then `cold` or `warm` for that one alone.
    static func run(_ spec: String, app: AppDelegate, path: String) {
        let words = spec.split(separator: " ")
        let rounds = words.first.flatMap { Int($0) } ?? 10
        let only = words.dropFirst().first
        Task { @MainActor in
            // An unseen panel's app is napped, and its beats come a second late.
            let awake = ProcessInfo.processInfo.beginActivity(options: [.userInitiated, .latencyCritical], reason: "summon bench")
            defer { ProcessInfo.processInfo.endActivity(awake) }
            var report: [String: Any] = ["rounds": rounds]
            for cold in [true, false] where only == nil || only == (cold ? "cold" : "warm") {
                // A warm series starts from an open that has settled.
                if !cold { _ = await open(app) }
                var done: [Round] = []
                for _ in 0..<rounds {
                    await close(app, releasing: cold)
                    done.append(await open(app))
                }
                report[cold ? "cold" : "warm"] = summary(done)
            }
            app.closePanel()
            PanelDriver.write(state: report, to: path)
        }
    }

    private static func close(_ app: AppDelegate, releasing: Bool) async {
        app.closePanel()
        try? await Task.sleep(for: .milliseconds(400))
        guard releasing else { return }
        app.releasePanel()
        try? await Task.sleep(for: .milliseconds(300))
    }

    private static func open(_ app: AppDelegate) async -> Round {
        let started = CACurrentMediaTime()
        app.debugShowPanel()
        CATransaction.flush()
        let frame = CACurrentMediaTime()
        // A beat every millisecond the main thread is free: a gap is a key kept waiting.
        var beat = frame, field = app.panelFieldFocused ? frame : nil, key = 0.0, later = 0.0
        let heart = DispatchSource.makeTimerSource(flags: .strict, queue: .main)
        heart.schedule(deadline: .now(), repeating: .milliseconds(1), leeway: .nanoseconds(0))
        heart.setEventHandler {
            MainActor.assumeIsolated {
                let now = CACurrentMediaTime()
                if beat - frame < 0.25 { key = max(key, now - beat) } else { later = max(later, now - beat) }
                if field == nil, app.panelFieldFocused { field = now }
                beat = now
            }
        }
        heart.resume()
        try? await Task.sleep(for: .seconds(1))
        heart.cancel()
        return Round(frameMs: (frame - started) * 1000, fieldMs: ((field ?? .infinity) - started) * 1000,
                     keyMs: key * 1000, laterMs: later * 1000)
    }

    private static func summary(_ rounds: [Round]) -> [String: Any] {
        func row(_ values: [Double]) -> [String: Double] {
            let sorted = values.map { min($0, 9999) }.sorted()
            func rounded(_ value: Double) -> Double { (value * 100).rounded() / 100 }
            return ["min": rounded(sorted.first ?? 0), "median": rounded(sorted.isEmpty ? 0 : sorted[sorted.count / 2]),
                    "max": rounded(sorted.last ?? 0)]
        }
        return ["frameMs": row(rounds.map(\.frameMs)), "fieldMs": row(rounds.map(\.fieldMs)),
                "keyMs": row(rounds.map(\.keyMs)), "laterMs": row(rounds.map(\.laterMs))]
    }
}
#endif
