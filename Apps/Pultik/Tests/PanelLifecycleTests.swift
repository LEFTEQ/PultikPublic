import SwiftUI
import XCTest
@testable import Pultik

final class PanelLifecycleTests: XCTestCase {
    @MainActor
    func testHiddenPanelDiscardsBothHostingReferences() {
        _ = NSApplication.shared
        var panel: StatusPanel?
        weak var container: NSViewController?
        weak var host: NSViewController?
        autoreleasepool {
            let created = StatusPanel(rootView: Text("Memory lifecycle"))
            panel = created
            container = created.contentViewController
            host = created.contentViewController?.children.first
            XCTAssertNotNil(host)
            created.discardContent()
            XCTAssertNil(created.contentViewController)
        }
        withExtendedLifetime(panel) {
            XCTAssertNil(container)
            XCTAssertNil(host, "both the container and panel must release their host")
        }
    }

    /// The session travels the environment by reference, so a summon changes no environment value:
    /// a canvas (`NSViewRepresentable`) still has to hear it, or it draws on in the hidden panel.
    @MainActor
    func testACanvasHearsThePanelOpenAndClose() {
        struct Probe: NSViewRepresentable {
            let heard: (Bool) -> Void
            func makeNSView(context _: Context) -> NSView { NSView() }
            func updateNSView(_: NSView, context: Context) { heard(context.environment.panelSession?.isPresented == true) }
        }
        _ = NSApplication.shared
        let session = PanelSession()
        var heard: [Bool] = []
        let panel = StatusPanel(rootView: Probe { heard.append($0) }.environment(\.panelSession, session))
        panel.prewarm()
        for present in [true, false] {
            if present { session.markPresented() } else { session.markDismissed() }
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
            panel.settle()
        }
        XCTAssertEqual(heard, [false, true, false])
    }

    /// What a view reads on entering is read again after a while away, never on every glance.
    @MainActor
    func testAVisitStartsAfterThePanelWasHiddenForAWhile() {
        let session = PanelSession()
        let start = Date()
        session.markPresented(at: start)
        session.markDismissed(at: start)
        session.markPresented(at: start.addingTimeInterval(29))
        XCTAssertEqual(session.visit, 0)
        session.markDismissed(at: start.addingTimeInterval(40))
        session.markPresented(at: start.addingTimeInterval(70))
        XCTAssertEqual(session.visit, 1)
        XCTAssertEqual(session.generation, 3)
    }

    /// A summon finds the panel standing where it opens: the place is restored as it hides, and
    /// turns Home once the timeout passes, not under the key.
    @MainActor
    func testTheHiddenPanelAlreadyStandsWhereTheNextSummonLands() {
        let place = PanelPlace()
        let start = Date()
        place.presented(at: start)
        place.router.enter(.prs, select: "pr:1", openDetail: true)
        place.rested(on: place.router.place, since: start, now: start.addingTimeInterval(2))
        place.router.leave()
        place.dismissed(at: start.addingTimeInterval(3))
        XCTAssertEqual(place.router.module, .prs, "restored while hidden")
        let standing = place.router.place
        place.expire(at: start.addingTimeInterval(60))
        place.presented(at: start.addingTimeInterval(60))
        XCTAssertEqual(place.router.place, standing)

        place.dismissed(at: start.addingTimeInterval(61))
        place.expire(at: start.addingTimeInterval(61 + 16 * 60))
        XCTAssertNil(place.router.module, "Home, before any summon")
    }

    /// The panel is one fixed frame and is never measured: laid out hidden for the screen a
    /// summon would open on, and again when that screen's frame is another.
    @MainActor
    func testTheHiddenPanelTakesTheFixedFrameOfEachScreen() {
        // As `PanelShell`: the root takes exactly the frame.
        struct Root: View {
            var body: some View {
                Color.clear.frame(width: PanelMetrics.shared.panelSize.width, height: PanelMetrics.shared.panelSize.height)
            }
        }
        _ = NSApplication.shared
        defer { PanelMetrics.shared.debugSize = nil }
        let panel = StatusPanel(rootView: Root())
        for size in [NSSize(width: 900, height: 500), NSSize(width: 800, height: 420)] {
            PanelMetrics.shared.debugSize = size
            panel.prewarm()
            XCTAssertEqual(panel.frame.width, size.width, accuracy: 0.5)
            XCTAssertEqual(panel.frame.height, size.height, accuracy: 0.5)
        }
    }

    /// Stay in Pultík AC 2 (D1): a detail rested on for 1.5 s survives an
    /// Esc run out of it and a dismiss; resting on Home returns Home; hidden
    /// past 15 minutes opens on Home.
    @MainActor
    func testASummonReturnsToTheLastPlaceDwelledOn() {
        let place = PanelPlace()
        let router = place.router
        let start = Date()
        place.presented(at: start)
        router.enter(.prs, select: "pr:1", openDetail: true)
        router.push(DetailRef(kind: .run, id: "gh:o/r/run/9"))
        place.rested(on: router.place, since: start, now: start.addingTimeInterval(1.6))
        // Esc ×4 — the card, the detail, the selection, the module — each
        // faster than the dwell, then the panel closes.
        var at = start.addingTimeInterval(1.6)
        for peel in [{ router.pop() }, { router.closeDetail() }, { router.select(nil) }, { router.leave() }] {
            peel()
            place.rested(on: router.place, since: at, now: at.addingTimeInterval(0.3))
            at.addTimeInterval(0.3)
        }
        place.dismissed(at: at)
        place.presented(at: at.addingTimeInterval(35))
        XCTAssertEqual(router.module, .prs)
        XCTAssertEqual(router.selection, "pr:1")
        XCTAssertTrue(router.detailOpen)
        XCTAssertEqual(router.stack, [DetailRef(kind: .run, id: "gh:o/r/run/9")])

        router.leave()
        at.addTimeInterval(40)
        place.rested(on: router.place, since: at, now: at.addingTimeInterval(2))
        place.dismissed(at: at.addingTimeInterval(2))
        place.presented(at: at.addingTimeInterval(10))
        XCTAssertNil(router.module, "resting on Home returns Home")

        router.enter(.ci, select: "run:1", openDetail: true)
        place.rested(on: router.place, since: at, now: at.addingTimeInterval(20))
        place.dismissed(at: at.addingTimeInterval(20))
        place.presented(at: at.addingTimeInterval(20 + 16 * 60))
        XCTAssertNil(router.module, "hidden past 15 minutes opens on Home")
        XCTAssertFalse(router.detailOpen)
    }
}
