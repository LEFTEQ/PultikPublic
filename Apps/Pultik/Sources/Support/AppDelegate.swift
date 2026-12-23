import AppKit
import Links
import SwiftUI

/// Pultík owns its status item directly instead of using SwiftUI's `MenuBarExtra`.
///
/// `MenuBarExtra` routes through Control Center, which persists a per-app
/// "hidden" flag ("NSStatusItem VisibleCC Item-N"). Once that flag flips to 0 —
/// macOS does it on its own when an item is dropped from a crowded menu bar —
/// the icon never comes back, and AppKit terminates the whole app on removal
/// ("StatusBar: 0 terminating on removal"). A hand-made NSStatusItem with
/// `isVisible` forced true is immune to both.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    static private(set) var shared: AppDelegate?

    private var statusItem: NSStatusItem?
    private var lastIconState: IconState?
    /// Everything the status item's image is drawn from; a change re-renders.
    private struct IconState: Equatable {
        let aggregate: AggregateState
        let alerts: Int
        let alertCritical: Bool
        let awake: Bool
        let prodDots: [ProdGlance.Dot]
        let pulseOn: Bool
        let dark: Bool
    }

    /// Pulses an unseen red prod dot; runs only while one exists.
    private var pulseTimer: Timer?
    private var pulseOn = true
    /// A prod notification's deployment, held until the panel view takes it
    /// (`takePendingProdKey`) — the view may not exist yet when it lands.
    private var pendingProdKey: String?
    /// A `pultik://` link, held the same way (`takePendingLink`).
    private var pendingLink: PultikLink?
    /// The menu bar flips light/dark without any store change; a coloured
    /// icon (prod dots) resolves `.primary` at render time, so re-render then.
    private var appearanceObservation: NSKeyValueObservation?
    /// Built in the background after launch and kept, laid out and current, for the app's
    /// life: a summon only orders it in. Critical memory pressure alone drops it (`releasePanel`).
    private var panel: StatusPanel?
    private var memoryPressure: DispatchSourceMemoryPressure?
    private let panelSession = PanelSession()
    /// Where a summon lands (stay in Pultík D1): the router lives here, not
    /// in the view, so the place survives the hosting tree's release.
    private let panelPlace = PanelPlace()
    /// Lazy: `StatusStore.init` loads settings.json and saves it whenever a
    /// migration changes it, so a stored `let` wrote the operator's real file
    /// from the XCTest host before the early return below could stop it.
    private lazy var store = StatusStore.shared
    private var userRequestedQuit = false
    private var sigtermSource: DispatchSourceSignal?

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Hosting XCTest (`PultikTests`): no status item, hotkey, poller or
        // settings write may run beside the installed app.
        if ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil { return }
        AppDelegate.shared = self
        installSigtermHandler()
        store.onChange = { [weak self] in self?.updateIcon() }
        store.onRefreshComplete = { [weak self] in
            // Run after response decoding locals and autoreleased objects
            // leave scope; only the headless monitor trims between polls.
            DispatchQueue.main.async {
                guard let self, !self.panelSession.isPresented else { return }
                // The hidden tree draws what just landed now, not at the next summon.
                self.panel?.settle()
                malloc_zone_pressure_relief(nil, 0)
            }
        }
        // Touching the singleton re-arms a persisted Never Sleep at launch.
        AwakeStore.shared.onChange = { [weak self] in self?.updateIcon() }
        #if DEBUG
        // A capture launch starts polling once the panel is scheduled (below);
        // normal Debug and every Release launch are unchanged.
        if debugPanelDelay == nil { store.startPolling() }
        #else
        store.startPolling()
        #endif
        Notifier.requestPermission()
        store.enableLoginItemOnFirstRun()
        // The radar is a background clock, not a Settings feature: touching
        // the singleton here runs its launch tick and arms the daily timer.
        // Reached only through IntegrationRegistry, it would never have run
        // until someone opened Integrations.
        _ = ExpiryRadarStore.shared
        // Same reason: the gate is otherwise reached only by the next
        // notification or by opening Integrations, so anything held when the
        // app last quit would sit in focus-queue.json until something
        // happened to wake it. Touching it here runs its flush-or-arm.
        _ = FocusGate.shared

        HotKey.onPress = {
            // The keyboard's way out of a blackout (spec 2026-09-10
            // decision 7): the summon wakes the screens, then opens as usual.
            BrightnessStore.shared.wake()
            AppDelegate.shared?.togglePanel(nil)
        }
        let preferences = Preferences.load()
        HotKey.register(spec: preferences.hotkey, fallback: preferences.resolvedProfile.hotkey)

        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.isVisible = true
        item.button?.imagePosition = .imageLeading
        item.button?.target = self
        item.button?.action = #selector(togglePanel(_:))
        statusItem = item
        appearanceObservation = item.button?.observe(\.effectiveAppearance) { _, _ in
            Task { @MainActor in AppDelegate.shared?.updateIcon() }
        }
        updateIcon()

        prewarmPanel()

        #if DEBUG
        // Remote control for hands-off verification (tools/panel-drive.sh).
        PanelDriver.start()
        // Deterministic native-UI capture without synthesizing a global
        // hotkey. Release builds remain summon-only; UI verification can run
        // the Debug binary with PULTIK_OPEN_PANEL=<delay-seconds> and inspect
        // the real panel after live integrations have had time to refresh.
        if let delay = debugPanelDelay {
            Task { [weak self] in
                guard let self else { return }
                DispatchQueue.main.asyncAfter(deadline: .now() + max(0.25, delay)) { [weak self] in
                    self?.debugShowPanel()
                }
                self.store.startPolling()
            }
        }
        #endif
    }

    #if DEBUG
    private var debugPanelDelay: TimeInterval? {
        ProcessInfo.processInfo.environment["PULTIK_OPEN_PANEL"].flatMap(TimeInterval.init)
    }
    #endif

    // MARK: - Icon

    func updateIcon() {
        guard let button = statusItem?.button else { return }
        let awake = AwakeStore.shared.isAwake
        // No strip until Hlídač has answered once: an undeployed Hlídač
        // must not paint five grey rings into everyone's menu bar.
        let dots = store.prodDigest == nil ? [] : store.prodDots
        syncPulse(dots)
        let iconState = IconState(
            aggregate: store.aggregate,
            alerts: store.badgeAlertCount, alertCritical: store.badgeAlertCritical, awake: awake,
            prodDots: dots, pulseOn: pulseOn,
            dark: button.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua)
        if lastIconState.map({ $0 != iconState }) ?? true {
            button.image = MenuBarIconView.render(iconState.aggregate,
                                                  alertCount: iconState.alerts,
                                                  alertCritical: iconState.alertCritical,
                                                  awake: iconState.awake, prodDots: iconState.prodDots,
                                                  pulseOn: iconState.pulseOn, dark: iconState.dark)
            lastIconState = iconState
        }
        // The icon draws the unread count and critical state — unseen
        // firing criticals, one bell; the tooltip and
        // a11y label are the only places a VoiceOver user can reach them —
        // the prod dots too, spoken in the same order they are drawn.
        let unread = store.badgeAlertCount
        let prod = dots.isEmpty ? nil : store.prodGlance.spoken(seenRed: store.prodSeenRed)
        let description = (unread == 0
            ? "Pultík — command center (⌥Space)"
            : "Pultík — \(unread) unread alert\(unread == 1 ? "" : "s")"
                + "\(store.badgeAlertCritical ? ", critical" : "") (⌥Space)")
            + (prod.map { " — \($0)" } ?? "")
            + (awake ? " — Never Sleep on" : "")
        button.toolTip = description
        button.setAccessibilityLabel(description)
        statusItem?.isVisible = true
    }

    /// One timer while any prod dot pulses, none otherwise — the icon is
    /// re-rendered only on the beat it changes.
    private func syncPulse(_ dots: [ProdGlance.Dot]) {
        if dots.contains(where: \.pulsing) {
            guard pulseTimer == nil else { return }
            pulseTimer = Timer.scheduledTimer(withTimeInterval: 0.8, repeats: true) { _ in
                Task { @MainActor in
                    guard let delegate = AppDelegate.shared else { return }
                    delegate.pulseOn.toggle()
                    delegate.updateIcon()
                }
            }
        } else if pulseTimer != nil {
            pulseTimer?.invalidate()
            pulseTimer = nil
            pulseOn = true
        }
    }

    // MARK: - Panel

    /// Builds the panel off the first summon's back, once launch has settled; laid out again
    /// whenever the screen a summon would open on changes, so that never waits for the key either.
    private func prewarmPanel() {
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in _ = self?.warmPanel() }
        let refit: @Sendable (Notification) -> Void = { _ in
            Task { @MainActor in
                guard let delegate = AppDelegate.shared, !delegate.panelSession.isPresented else { return }
                delegate.panel?.prewarm()
            }
        }
        NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main, using: refit)
        NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main, using: refit)

        let source = DispatchSource.makeMemoryPressureSource(eventMask: [.normal, .critical], queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                guard let self, let event = self.memoryPressure?.data, !self.panelSession.isPresented else { return }
                if event.contains(.critical) { self.releasePanel() } else { _ = self.warmPanel() }
            }
        }
        source.resume()
        memoryPressure = source
    }

    /// The panel, building it on demand. The view drives
    /// its per-open lifecycle off `panelSession` (see PanelSession) — the
    /// window's `onClose` is the one funnel every dismiss path (Esc, click
    /// away, resignKey, explicit close) already goes through.
    private func warmPanel() -> StatusPanel {
        if let panel { return panel }
        let panel = StatusPanel(rootView: StatusPanelView(store: store, session: panelSession, place: panelPlace))
        panel.onClose = { [weak self] in self?.panelDidClose() }
        panel.prewarm()
        self.panel = panel
        return panel
    }

    private func panelDidClose() {
        guard panelSession.isPresented else { return }
        panelSession.markDismissed()
        // Reset and laid out now, while nobody waits.
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.panelSession.isPresented else { return }
            self.panel?.settle()
        }
        // A quick reopening invalidates both, including when another
        // dismiss happens before the older deadline. No view data is captured.
        whileHidden(after: 30) { $0.releaseCanvases() }
        whileHidden(after: store.homeAfter + 1) {
            $0.panelPlace.expire()
            $0.panel?.settle()
        }
    }

    /// Runs `work` once the panel has stayed hidden for `seconds` since this dismiss.
    private func whileHidden(after seconds: TimeInterval, _ work: @escaping @MainActor (AppDelegate) -> Void) {
        let generation = panelSession.generation
        DispatchQueue.main.asyncAfter(wallDeadline: .now() + seconds) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, !self.panelSession.isPresented,
                      self.panelSession.generation == generation else { return }
                work(self)
            }
        }
    }

    /// Critical memory pressure: the hidden tree goes too, and is built again once it eases.
    func releasePanel() {
        autoreleasepool {
            panel?.discardContent()
            panel = nil
        }
        releaseCanvases()
    }

    /// What a hidden panel need not hold: the tree stays, its canvases let go of their engines
    /// and take them again from the feeds when it next shows.
    private func releaseCanvases() {
        // Timeline pages go (vt-7781 D10), and the canvases' engines with
        // their GPU devices.
        store.releaseTimelines()
        TimelineStage.shared.release()
        // Return freed view allocations to macOS instead of retaining
        // tens of MiB of empty allocator pages until memory pressure.
        // Highlight runs stay (instant PR open): a diff reopened after
        // the release draws in colour at once, and the cache is bounded.
        Task {
            await SymbolIndex.shared.purge()
            await MainActor.run { _ = malloc_zone_pressure_relief(nil, 0) }
        }
        malloc_zone_pressure_relief(nil, 0)
    }

    @objc private func togglePanel(_ sender: Any?) {
        #if DEBUG
        let started = ProcessInfo.processInfo.systemUptime
        #endif
        let panel = warmPanel()
        if panel.isVisible {
            panel.close()
            return
        }

        // Status-item click anchors under the item; the ⌥Space summon opens
        // Spotlight-style, centered on the focused screen.
        present(panel) {
            if sender != nil, let button = statusItem?.button {
                panel.show(under: button)
            } else {
                panel.showCentered()
            }
        }
        #if DEBUG
        debugLastSummonMilliseconds = (ProcessInfo.processInfo.systemUptime - started) * 1000
        #endif
    }

    /// A summon puts the finished picture on screen, then does its per-open work: the hidden
    /// tree already stands where it opens, so nothing it re-reads may hold back the first frame.
    private func present(_ panel: StatusPanel, show: () -> Void) {
        // Normally a no-op; a Mac that slept past the timeout catches up here.
        panelPlace.expire()
        // A notification or a link lands on what it names: its frame is the first one.
        let landing = pendingProdKey != nil || pendingLink != nil
        if landing { panelSession.markPresented() }
        show()
        CATransaction.flush()
        DispatchQueue.main.async { [weak self] in
            guard let self, panel.isVisible else { return }
            if !self.panelSession.isPresented { self.panelSession.markPresented() }
            Task { await self.store.refreshIfStale() }
        }
    }

    /// A notification click: the panel opens (never toggles shut) with
    /// `rail` unfolded, so a firing critical is on screen when it lands.
    func showPanel(unfolding rail: String) {
        store.setRail(rail, collapsed: false)
        guard panel?.isVisible != true else { return }
        togglePanel(nil)
    }

    /// A prod notification click: the panel opens (never toggles shut) and
    /// the view switches to the `.h` overview matrix with `key` expanded.
    /// A closed panel takes the key as it presents (`takePendingProdKey`);
    /// an open one is told through `.pultikOpenProd`.
    func showProd(key: String) {
        pendingProdKey = key
        let wasVisible = panel?.isVisible == true
        if !wasVisible { togglePanel(nil) }
        if wasVisible {
            NotificationCenter.default.post(name: .pultikOpenProd, object: nil, userInfo: ["key": key])
        }
    }

    /// The pending prod deployment, once: nil after the first taker.
    func takePendingProdKey() -> String? {
        defer { pendingProdKey = nil }
        return pendingProdKey
    }

    /// A `pultik://` click from another app or a page. An unknown link is
    /// logged and dropped (Packages/Links parses strictly).
    func application(_ application: NSApplication, open urls: [URL]) {
        for url in urls {
            guard let link = PultikLink(url) else {
                NSLog("pultik: ignored link %@", url.absoluteString)
                continue
            }
            open(link)
        }
    }

    /// The panel opens (never toggles shut) on what `link` names: a PR's
    /// detail handed over like a prod notification's key, Prod on its
    /// deployment, or a rail unfolded.
    func open(_ link: PultikLink) {
        switch link {
        case .pr:
            pendingLink = link
            let wasVisible = panel?.isVisible == true
            if !wasVisible { togglePanel(nil) }
            if wasVisible {
                NotificationCenter.default.post(name: .pultikOpenLink, object: nil)
            }
        case let .prod(key):
            showProd(key: key)
        case let .panel(rail):
            showPanel(unfolding: rail)
        }
    }

    /// The pending link, once: nil after the first taker.
    func takePendingLink() -> PultikLink? {
        defer { pendingLink = nil }
        return pendingLink
    }

    /// A text field of the panel holds its keys: what is typed next lands in it.
    var panelFieldFocused: Bool { panel?.firstResponder is NSTextView }

    func closePanel() {
        guard let panel, panel.isVisible else { return }
        panel.close()
    }

    #if DEBUG
    private var debugLastSummonMilliseconds: Double = 0
    /// The screen the last `open` named: a re-summon without one (`size`)
    /// stays on it instead of jumping to the focused screen.
    private var debugTestScreen: String?

    /// Available even when the panel is hidden; includes compressed pages.
    func debugWriteMetrics(to path: String) {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let result = withUnsafeMutablePointer(to: &info) { pointer in
            pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        guard result == KERN_SUCCESS else {
            NSLog("pultik: memory metrics failed: %d", result)
            return
        }
        PanelDriver.write(state: [
            "footprintBytes": info.phys_footprint,
            "panelResident": panel != nil,
            "presented": panelSession.isPresented,
            "panelScreen": panel?.screen?.localizedName ?? "",
            "summonMilliseconds": debugLastSummonMilliseconds,
            "semaforRequests": SemaforClient.requests.snapshot,
            "refreshing": store.isRefreshing,
            "inboxCount": store.inbox.count,
            "badgeAlertCount": store.badgeAlertCount,
            "badgeAlertCritical": store.badgeAlertCritical,
            "unseenFiringCount": store.unseenFiringCount,
            // vt-7781 D10: the canvases' engines live only until the hidden release.
            "timelineEngines": TimelineStage.shared.debugEngines,
        ], to: path)
    }

    /// Test summons go to `screen` (`panel-drive.sh open` resolves Toolkit's
    /// `qa` role), else the last one `open` named, else the launch's
    /// `-ToolkitScreen`, when it is connected — an already-visible panel
    /// included; else the focused screen. Ordinary hotkey and status-item
    /// summons still follow the user's screen.
    func debugShowPanel(on screen: String? = nil) {
        let started = ProcessInfo.processInfo.systemUptime
        let panel = warmPanel()
        // A bench on the screen the operator is using: laid out and committed like any
        // summon, but transparent and click-through.
        if ProcessInfo.processInfo.environment["PULTIK_GHOST_PANEL"] == "1" {
            panel.alphaValue = 0
            panel.ignoresMouseEvents = true
        }
        let screens = NSScreen.screens
        if let screen, !screen.isEmpty { debugTestScreen = screen }
        let wanted = debugTestScreen ?? PanelTestDisplay.launchScreen
        let preferredScreen = PanelTestDisplay.preferredIndex(in: screens.map(\.localizedName), wanted: wanted)
            .map { screens[$0] }
        present(panel) { panel.showCentered(on: preferredScreen, takeKey: false) }
        debugLastSummonMilliseconds = (ProcessInfo.processInfo.systemUptime - started) * 1000
    }


    /// PanelDriver `capture`: the panel's own window to a PNG.
    func debugCapturePanel(to path: String) {
        guard let panel, panel.isVisible else {
            NSLog("pultik: debug capture — panel is not open")
            return
        }
        if panel.alphaValue == 0 {
            // `PULTIK_GHOST_PANEL`: seen for as long as the capture takes.
            panel.alphaValue = 1
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { panel.alphaValue = 0 }
        }
        // Popovers (Clear this) live in their own windows; composite them over the panel.
        let popovers = NSApp.windows.filter { $0.isVisible && String(describing: type(of: $0)).contains("Popover") }
        PanelDriver.capture(window: panel, also: popovers, to: path)
    }
    #endif

    // MARK: - Settings & quit

    /// Pultík owns the Settings window outright (see SettingsWindow). It used
    /// to fire `showSettingsWindow:` into the responder chain to summon the
    /// SwiftUI `Settings` scene — in an LSUIElement app that selector goes
    /// nowhere, so the gear button closed the panel and opened nothing.
    func openSettings() {
        closePanel()
        SettingsWindow.shared.show()
    }

    func quit() {
        userRequestedQuit = true
        NSApplication.shared.terminate(nil)
    }

    /// The always-running promise: nothing but an explicit Quit — not a stray
    /// ⌘Q relayed at the wrong moment, not a scripted `terminate` — takes the
    /// menu bar surface down.
    ///
    /// But SYSTEM termination must always win. Logout, shutdown and restart
    /// deliver a quit Apple event stamped with a `kAEQuitReason` attribute
    /// (kAELogOut / kAEShutDown / kAERestart); refusing it hangs the user's
    /// logout until macOS force-kills us — which lands PAST
    /// `applicationWillTerminate`, so the fan release below never runs and
    /// pinned fans survive the session. Stray ⌘Q and scripted `quit` events
    /// carry no reason attribute, so its mere presence is the
    /// system-initiated signal.
    ///
    /// Ported from Vitrinka Snap (`apps/snap/.../AppDelegate.swift`, commit
    /// 5b0f180b), which found the hole in this guard while copying it.
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if userRequestedQuit { return .terminateNow }
        if let event = NSAppleEventManager.shared().currentAppleEvent,
           event.eventClass == AEEventClass(kCoreEventClass),
           event.eventID == AEEventID(kAEQuitApplication),
           event.attributeDescriptor(forKeyword: AEKeyword(kAEQuitReason)) != nil {
            return .terminateNow
        }
        return .terminateCancel
    }

    /// AppKit converts SIGTERM into `-terminate:`, so the guard above swallows
    /// `kill -TERM` outright — the process simply survives it. A signal must
    /// mean quit: ignore it at the libc layer and route a dispatch source
    /// through the same `quit()` path, so fans are released exactly as on any
    /// real exit.
    ///
    /// The source listens on a BACKGROUND queue on purpose: the graceful path
    /// needs the main thread, and the main thread can be wedged (Snap sampled
    /// a keychain ACL prompt inside `SecItemCopyMatching` parking launch
    /// itself). SIGTERM has to win anyway, so a 2 s grace window is followed by
    /// a hard exit.
    ///
    /// That fallback deliberately does NOT try to release fans by hand:
    /// `FanStore.releaseAllOnQuit()` is `@MainActor` and ends in a synchronous
    /// SMC write, so calling it from this queue is exactly the wrong move when
    /// the main thread is the thing that is stuck. The helper's own idle
    /// watchdog reverts every hold after 60 s without a client request — that
    /// is the documented backstop for precisely this case.
    private func installSigtermHandler() {
        signal(SIGTERM, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .global())
        source.setEventHandler {
            Task { @MainActor in AppDelegate.shared?.quit() }
            DispatchQueue.global().asyncAfter(deadline: .now() + 2) { exit(0) }
        }
        source.resume()
        sigtermSource = source
    }

    func applicationWillTerminate(_ notification: Notification) {
        // Never leave fans pinned by a controller that no longer exists —
        // the helper's idle watchdog is the backstop, not the plan.
        // `instance`, not `shared`: a run that never touched fan UI must not
        // open AppleSMC (discovery + safe reset) just to tear it down.
        FanStore.instance?.releaseAllOnQuit()
    }
}

extension Notification.Name {
    /// Posted by `AppDelegate.showProd(key:)`; `userInfo["key"]` is the
    /// deployment the panel should open on the `.h` matrix.
    static let pultikOpenProd = Notification.Name("dev.example.pultik.openProd")
    /// Posted by `AppDelegate.application(_:open:)` while the panel is up;
    /// the view takes the link through `takePendingLink()`.
    static let pultikOpenLink = Notification.Name("dev.example.pultik.openLink")
}
