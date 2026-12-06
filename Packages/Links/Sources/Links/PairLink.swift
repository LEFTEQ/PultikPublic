import Foundation

/// A link that names a door to pair with in the agent shell that registers `scheme`:
/// `<scheme>://pair/<host>[:<port>]`. It carries only the door's address (no secret, no
/// person, no code), which the shell dials as `wss://<host>[:<port>]` and then pairs as if
/// it were typed: GitHub's code, then an approval on a device already paired.
///
/// Exactly one segment follows `pair`: a DNS name (letters, digits, `-` and `_` in labels of
/// at most 63, at most 253 in all, the last label beginning with a letter, so never an IP
/// literal in any form, dotted or hex; a one-label name stays, as a private DNS may serve one)
/// and, optionally, `:` and a port of 1 to 65535. Never a userinfo, a port on `pair`, a
/// query, a fragment, a percent-encoding or a further path: a link that is anything more is
/// no pair link. As with `SessionLink`, the scheme is the shell's brand, passed in.
public struct PairLink: Hashable, Sendable {
    /// The link's host: `<scheme>://pair/…`.
    public static let host = "pair"

    /// The shell's URL scheme, lowercased.
    public let scheme: String
    /// The door's DNS name, lowercased.
    public let door: String
    /// The door's port, nil for wss's own.
    public let port: Int?

    /// Nil when `scheme` is not a URL scheme, `door` is no DNS name as above, or `port` is
    /// outside 1 to 65535.
    public init?(scheme: String, door: String, port: Int? = nil) {
        guard Self.isScheme(scheme), Self.isDNSName(door) else { return nil }
        if let port, !(1...65535).contains(port) { return nil }
        self.scheme = scheme.lowercased()
        self.door = door.lowercased()
        self.port = port
    }

    /// `url` when it is exactly `<scheme>://pair/<host>[:<port>]`.
    public init?(_ url: URL, scheme: String) {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              components.scheme?.lowercased() == scheme.lowercased(),
              components.host?.lowercased() == Self.host,
              components.user == nil, components.password == nil, components.port == nil,
              components.query == nil, components.fragment == nil
        else { return nil }
        let path = components.percentEncodedPath
        guard path.hasPrefix("/") else { return nil }
        let authority = path.dropFirst()
        guard !authority.isEmpty, !authority.contains("/"), !authority.contains("%") else { return nil }
        var door = Substring(authority), port: Int?
        if let colon = authority.lastIndex(of: ":") {
            let digits = authority[authority.index(after: colon)...]
            guard !digits.isEmpty, digits.count <= 5, digits.utf8.allSatisfy({ (48...57).contains($0) }),
                  digits.first != "0", let number = Int(digits)
            else { return nil }
            door = authority[..<colon]
            port = number
        }
        self.init(scheme: scheme, door: String(door), port: port)
    }

    /// `url` read as a pair link when it is one (`init(_:scheme:)`), from text as a scan or a
    /// paste gives it: surrounding whitespace is dropped, nothing else is forgiven.
    public init?(text: String, scheme: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmed) else { return nil }
        self.init(url, scheme: scheme)
    }

    /// `<host>[:<port>]`, as the link and the door's address both carry it.
    public var authority: String {
        port.map { "\(door):\($0)" } ?? door
    }

    /// The link itself.
    public var url: URL {
        var components = URLComponents()
        components.scheme = scheme
        components.host = Self.host
        // A DNS name and a port need no percent-encoding in a path segment (RFC 3986's pchar).
        components.percentEncodedPath = "/" + authority
        // A valid scheme, a fixed host and a rooted path always make a URL.
        return components.url!
    }

    /// The address the door is dialed at: `wss://<host>[:<port>]`.
    public var address: String { "wss://" + authority }

    /// RFC 3986: a letter, then letters, digits, `+`, `-` and `.`.
    private static func isScheme(_ text: String) -> Bool {
        text.range(of: #"^[A-Za-z][A-Za-z0-9+.-]*$"#, options: .regularExpression) != nil
    }

    /// A DNS name a certificate could name, with no trailing dot: at most 253 bytes of labels
    /// joined by dots, each 1 to 63 letters, digits, `_` or `-`, neither starting nor ending in
    /// `-`, the last not all digits (so no IPv4 literal; an IPv6 one holds `:` or `[`).
    private static func isDNSName(_ name: String) -> Bool {
        let bytes = Array(name.utf8)
        guard !bytes.isEmpty, bytes.count <= 253 else { return false }
        let labels = bytes.split(separator: UInt8(ascii: "."), omittingEmptySubsequences: false)
        let hyphen = UInt8(ascii: "-")
        for label in labels {
            guard (1...63).contains(label.count), label.first != hyphen, label.last != hyphen,
                  label.allSatisfy({ isDigit($0) || isLetter($0) || $0 == UInt8(ascii: "_") || $0 == hyphen })
            else { return false }
        }
        return (labels.last?.first).map(isLetter) == true
    }

    private static func isDigit(_ byte: UInt8) -> Bool { (48...57).contains(byte) }

    private static func isLetter(_ byte: UInt8) -> Bool { (65...90).contains(byte) || (97...122).contains(byte) }
}
