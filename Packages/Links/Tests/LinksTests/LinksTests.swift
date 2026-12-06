import Foundation
import Links
import XCTest

/// Both grammars build what they parse and parse what they build; Pultík's grammar stays
/// what links in the wild already use.
final class LinksTests: XCTestCase {
    private func url(_ raw: String) -> URL { URL(string: raw)! }

    // MARK: - pultik://

    /// The PR link is byte for byte what it always was, and round-trips.
    func testPRLinkKeepsItsGrammarAndRoundTrips() throws {
        let link = PultikLink.pr(repo: "octo-org/hello-world", number: 280)
        XCTAssertEqual(link.url.absoluteString, "pultik://pr/octo-org/hello-world/280")
        XCTAssertEqual(PultikLink(link.url), link)
        XCTAssertEqual(PultikLink(url("pultik://pr/octo-org/hello-world/280")), link)
        XCTAssertEqual(link.webURL?.absoluteString, "https://github.com/octo-org/hello-world/pull/280")
        // A trailing slash and a query never changed what a link names.
        XCTAssertEqual(PultikLink(url("pultik://pr/octo-org/hello-world/280/?from=x")), link)
    }

    /// Any page can fire the scheme: anything but a well-formed link is dropped.
    func testAnythingElseIsIgnored() {
        for raw in ["pultik://pr/octo-org/hello-world", "pultik://pr/a/b/0", "pultik://pr/a/b/1/extra",
                    "pultik://pr/a%2Fb/c/1", "pultik://pr/a/b%20c/1", "pultik://settings/x",
                    "pultik://panel/a/b", "pultik://panel/prod/a%2Fb", "pultik://panel",
                    "https://github.com/a/b/pull/1", "other://pr/a/b/1"] {
            XCTAssertNil(PultikLink(url(raw)), raw)
        }
    }

    /// A notification's panel links are the strings the persisted Focus queue holds.
    func testPanelLinksRoundTrip() {
        XCTAssertEqual(PultikLink.panel(rail: "firing").url.absoluteString, "pultik://panel/firing")
        XCTAssertEqual(PultikLink.prod(key: "web-prod").url.absoluteString, "pultik://panel/prod/web-prod")
        for link in [PultikLink.panel(rail: "firing"), .prod(key: "api-sk"), .pr(repo: "a/b.c", number: 7)] {
            XCTAssertEqual(PultikLink(link.url), link)
        }
        XCTAssertNil(PultikLink.prod(key: "x").webURL)
    }

    /// A GitHub PR page, on any of its tabs, is the link that opens it in Pultík; an issue,
    /// another host or a malformed number is not.
    func testGitHubPageBecomesAPRLink() {
        let link = PultikLink.pr(repo: "octo-org/hello.world", number: 12)
        for raw in ["https://github.com/octo-org/hello.world/pull/12",
                    "https://github.com/octo-org/hello.world/pull/12/files#diff-1",
                    "http://www.github.com/octo-org/hello.world/pull/12?w=1"] {
            XCTAssertEqual(PultikLink(webURL: url(raw)), link, raw)
        }
        for raw in ["https://github.com/octo-org/hello.world/issues/12", "https://gitlab.com/a/b/pull/1",
                    "https://github.com/a/b/pull/x", "https://github.com/a/pull/1", "pultik://pr/a/b/1"] {
            XCTAssertNil(PultikLink(webURL: url(raw)), raw)
        }
        XCTAssertEqual(link.webURL.flatMap(PultikLink.init(webURL:)), link)
    }

    // MARK: - <scheme>://session/

    /// The session reference is percent-encoded one segment, so names with spaces, slashes,
    /// `%` or non-ASCII letters round-trip.
    func testSessionLinkRoundTripsAnyReference() throws {
        let plain = try XCTUnwrap(SessionLink(scheme: "agentshell", session: "api-7"))
        XCTAssertEqual(plain.url.absoluteString, "agentshell://session/api-7")
        for session in ["api-7", "agt_demo-7", "1b2c3d4e-0000-4abc-8def-0123456789ab",
                        "pay ments/7", "100%", "kočka~é", "@a2"] {
            let link = try XCTUnwrap(SessionLink(scheme: "agentshell", session: session), session)
            XCTAssertEqual(SessionLink(link.url, scheme: "agentshell"), link, session)
            XCTAssertEqual(link.url.pathComponents.count, 2, "one segment: \(link.url)")
        }
        XCTAssertEqual(SessionLink(scheme: "agentshell", session: "pay ments/7")?.url.absoluteString,
                       "agentshell://session/pay%20ments%2F7")
    }

    /// The caller's scheme is the only one a session link answers to (any case), and the
    /// link is exactly one session.
    func testSessionLinkParsesOnlyItsOwnShape() {
        XCTAssertEqual(SessionLink(url("AgentShell://session/a1"), scheme: "agentshell")?.session, "a1")
        for raw in ["other://session/a1", "agentshell://session", "agentshell://session/a/b",
                    "agentshell://agent/a1", "agentshell://session/%20a1", "agentshell://session/a%0A1"] {
            XCTAssertNil(SessionLink(url(raw), scheme: "agentshell"), raw)
        }
    }

    /// A builder never makes a link the parser would refuse.
    func testSessionLinkRefusesWhatItCouldNotCarry() {
        XCTAssertNil(SessionLink(scheme: "agent shell", session: "a1"))
        XCTAssertNil(SessionLink(scheme: "1shell", session: "a1"))
        XCTAssertNil(SessionLink(scheme: "agentshell", session: ""))
        XCTAssertNil(SessionLink(scheme: "agentshell", session: " a1"))
        XCTAssertNil(SessionLink(scheme: "agentshell", session: "a\u{0}1"))
        XCTAssertNil(SessionLink(scheme: "agentshell", session: String(repeating: "a", count: 257)))
        XCTAssertNotNil(SessionLink(scheme: "agentshell", session: String(repeating: "a", count: 256)))
    }

    func testMergeLinkRoundTripsAPullRequestAndRefusesAnythingElse() throws {
        let link = try XCTUnwrap(MergeLink(scheme: "AgentShell", repo: "acme/web.app", number: 42))
        XCTAssertEqual(link.url.absoluteString, "agentshell://merge/acme/web.app/42")
        XCTAssertEqual(MergeLink(link.url, scheme: "agentshell"), link)
        XCTAssertNil(MergeLink(scheme: "agentshell", repo: "acme", number: 42))
        XCTAssertNil(MergeLink(scheme: "agentshell", repo: "acme/web/app", number: 42))
        XCTAssertNil(MergeLink(scheme: "agentshell", repo: "acme/web", number: 0))
        XCTAssertNil(MergeLink(url("agentshell://merge/acme/web"), scheme: "agentshell"))
        XCTAssertNil(MergeLink(url("agentshell://session/acme/web/42"), scheme: "agentshell"))
    }

    // MARK: - <scheme>://pair/

    /// A pair link carries the door's address alone and round-trips, a port included.
    func testPairLinkRoundTripsADoorAndItsPort() throws {
        let plain = try XCTUnwrap(PairLink(scheme: "AgentShell", door: "Door-A.example"))
        XCTAssertEqual(plain.url.absoluteString, "agentshell://pair/door-a.example")
        XCTAssertEqual(plain.address, "wss://door-a.example")
        XCTAssertEqual(PairLink(plain.url, scheme: "agentshell"), plain)
        let ported = try XCTUnwrap(PairLink(scheme: "agentshell", door: "door_b.example", port: 8443))
        XCTAssertEqual(ported.url.absoluteString, "agentshell://pair/door_b.example:8443")
        XCTAssertEqual(ported.address, "wss://door_b.example:8443")
        XCTAssertEqual(PairLink(ported.url, scheme: "agentshell"), ported)
        XCTAssertEqual(PairLink(text: "  agentshell://pair/door-a.example\n", scheme: "agentshell"), plain)
    }

    /// Anything but exactly one DNS name and an optional port is no pair link: a scanned code
    /// or a pasted text can be anything.
    func testPairLinkParsesOnlyItsOwnShape() {
        for raw in ["other://pair/door.example", "agentshell://pair", "agentshell://pair/",
                    "agentshell://pair/door.example/x", "agentshell://pair/door.example/",
                    "agentshell://pair/door.example?x=1", "agentshell://pair/door.example#x",
                    "agentshell://me@pair/door.example", "agentshell://pair:1/door.example",
                    "agentshell://pair/192.0.2.1", "agentshell://pair/%5B::1%5D", "agentshell://pair/[::1]",
                    "agentshell://pair/door.example:0", "agentshell://pair/door.example:65536",
                    "agentshell://pair/door.example:08443", "agentshell://pair/door.example:",
                    "agentshell://pair/door.example:+1", "agentshell://pair/do%6Fr.example",
                    "agentshell://pair/-door.example", "agentshell://pair/door..example",
                    "agentshell://pair/door.example.", "agentshell://session/door.example",
                    "agentshell://pair/0x7f000001", "agentshell://pair/0x7f.0x0.0x0.0x1",
                    "agentshell://pair/door.0example",
                    "wss://door.example"] {
            XCTAssertNil(PairLink(text: raw, scheme: "agentshell"), raw)
        }
        XCTAssertEqual(PairLink(text: "AGENTSHELL://PAIR/door.example:65535", scheme: "agentshell")?.port, 65535)
    }

    /// A builder never makes a link the parser would refuse.
    func testPairLinkRefusesWhatItCouldNotCarry() {
        XCTAssertNil(PairLink(scheme: "agent shell", door: "door.example"))
        XCTAssertNil(PairLink(scheme: "agentshell", door: ""))
        XCTAssertNil(PairLink(scheme: "agentshell", door: "door.example", port: 0))
        XCTAssertNil(PairLink(scheme: "agentshell", door: "door.example", port: 65536))
        XCTAssertNil(PairLink(scheme: "agentshell", door: "198.51.100.2"))
        XCTAssertNil(PairLink(scheme: "agentshell", door: String(repeating: "a", count: 64) + ".example"))
        XCTAssertNotNil(PairLink(scheme: "agentshell", door: String(repeating: "a", count: 63) + ".example"))
    }

    // MARK: - GitHub's device page (a door's verification_uri)

    private func refusal(_ raw: String) -> GitHubDevicePage.Refusal? {
        if case let .failure(reason) = GitHubDevicePage.check(raw) { reason } else { nil }
    }

    /// Only GitHub's device page opens, and what opens is the page itself.
    func testGitHubDevicePageOpensOnlyTheExactPage() throws {
        XCTAssertEqual(try GitHubDevicePage.check("https://github.com/login/device").get().absoluteString, GitHubDevicePage.address)
        XCTAssertEqual(try GitHubDevicePage.check("HTTPS://GitHub.COM/login/device").get().absoluteString, GitHubDevicePage.address)
    }

    /// Look-alike hosts, userinfo, ports, IDN, percent-encoding and anything more than the page
    /// are refused, each with its reason.
    func testGitHubDevicePageRefusesHostileAddressesWithTheirReason() {
        let cases: [(String, GitHubDevicePage.Refusal)] = [
            ("", .notAURL),
            ("github.com/login/device", .notAURL),
            ("1https://github.com/login/device", .notAURL),
            ("http://github.com/login/device", .notHTTPS),
            ("javascript:alert(1)", .notHTTPS),
            ("file:///login/device", .notHTTPS),
            ("https:github.com/login/device", .notGitHub),
            ("https:/github.com/login/device", .notGitHub),
            // Look-alike hosts.
            ("https://github.com.evil.example/login/device", .notGitHub),
            ("https://evil.example/github.com/login/device", .notGitHub),
            ("https://evil.example#@github.com/login/device", .notGitHub),
            ("https://evil.example?@github.com/login/device", .notGitHub),
            ("https://githuh.com/login/device", .notGitHub),
            ("https://www.github.com/login/device", .notGitHub),
            ("https://github.com./login/device", .notGitHub),
            ("https:///login/device", .notGitHub),
            // Userinfo.
            ("https://github.com@evil.example.com/login/device", .userinfo),
            ("https://user:pass@github.com/login/device", .userinfo),
            ("https://@github.com/login/device", .userinfo),
            ("https://github.com\\@evil.example/login/device", .userinfo),
            // Ports, 443 included.
            ("https://github.com:443/login/device", .port),
            ("https://github.com:8443/login/device", .port),
            ("https://github.com:/login/device", .port),
            // IDN and punycode.
            ("https://g\u{0456}thub.com/login/device", .unsafeCharacters),
            ("https://github\u{FF0E}com/login/device", .unsafeCharacters),
            ("https://github.com\u{2215}login/device", .unsafeCharacters),
            ("https://xn--gthub-cta.com/login/device", .notGitHub),
            // Percent-encoding.
            ("https://github%2Ecom/login/device", .notGitHub),
            ("https://%67ithub.com/login/device", .notGitHub),
            ("https://github.com%40evil.example/login/device", .notGitHub),
            ("https://github.com/login%2Fdevice", .notDevicePage),
            ("https://github.com/%6Cogin/device", .notDevicePage),
            // Around it, and more than the page.
            (" https://github.com/login/device", .unsafeCharacters),
            ("https://github.com/login/device\n", .unsafeCharacters),
            ("https://github.com/login/device\u{0}", .unsafeCharacters),
            ("https://github.com/login/device?next=https://evil.example", .notDevicePage),
            ("https://github.com/login/device#x", .notDevicePage),
            ("https://github.com/login/device/", .notDevicePage),
            ("https://github.com/login/device/../../evil", .notDevicePage),
            ("https://github.com/login/DEVICE", .notDevicePage),
            ("https://github.com", .notDevicePage),
            ("https://github.com/", .notDevicePage),
        ]
        for (raw, reason) in cases {
            XCTAssertEqual(refusal(raw), reason, raw.debugDescription)
        }
    }
}
