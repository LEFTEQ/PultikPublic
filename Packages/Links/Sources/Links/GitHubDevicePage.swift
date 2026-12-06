import Foundation

/// GitHub's device-flow page, the one address a door's `verification_uri` may name for an app to
/// open (F01 R4): exactly `https://github.com/login/device`. A door is a host the person paired
/// with, not GitHub, so what it sends is checked here before any browser sees it: anything else
/// is refused with its reason, and the app shows it in full and never opens it.
///
/// The scheme and the host compare without case (as URLs do); everything else is byte for byte:
/// no userinfo, no port (not even 443), the path `/login/device` exactly, no query, no fragment,
/// the host as written (no percent-encoding, no IDN or punycode look-alike, no trailing dot), and
/// nothing around it (no whitespace, no control or non-ASCII character). The text is read here
/// by hand, never by a URL parser, and what opens is ``address`` itself, never the door's text:
/// no two parsers can disagree about where it goes.
public enum GitHubDevicePage {
    /// The page, as GitHub's device flow names it.
    public static let address = "https://github.com/login/device"

    /// Why a `verification_uri` is not opened.
    public enum Refusal: Error, Equatable, Sendable {
        /// Not a URL at all.
        case notAURL
        /// A space, a control or a non-ASCII character: a link to GitHub has none, and a letter
        /// from another script can imitate GitHub's name.
        case unsafeCharacters
        /// Its scheme is not `https`.
        case notHTTPS
        /// It carries a user or a password (`user@host`), which can disguise the real host.
        case userinfo
        /// It names a port.
        case port
        /// Its host is not `github.com` exactly.
        case notGitHub
        /// It is GitHub, but not the device page: another path, a query or a fragment.
        case notDevicePage
    }

    /// The page to open for `uri`, or why it is refused.
    public static func check(_ uri: String) -> Result<URL, Refusal> {
        guard !uri.isEmpty else { return .failure(.notAURL) }
        guard uri.unicodeScalars.allSatisfy({ $0.isASCII && $0.value > 0x20 && $0.value != 0x7F }) else {
            return .failure(.unsafeCharacters)
        }
        // RFC 3986's scheme: a letter, then letters, digits, `+`, `-` and `.`, then `:`.
        guard let colon = uri.firstIndex(of: ":") else { return .failure(.notAURL) }
        let scheme = uri[..<colon]
        guard let first = scheme.unicodeScalars.first, CharacterSet.letters.contains(first),
              scheme.unicodeScalars.allSatisfy({ CharacterSet.alphanumerics.contains($0) || "+-.".unicodeScalars.contains($0) })
        else { return .failure(.notAURL) }
        guard scheme.lowercased() == "https" else { return .failure(.notHTTPS) }
        let rest = uri[uri.index(after: colon)...]
        guard rest.hasPrefix("//") else { return .failure(.notGitHub) }
        // The authority as written: after `//`, up to the path, the query or the fragment.
        let afterSlashes = rest.dropFirst(2)
        let authority = afterSlashes.prefix { !"/?#".contains($0) }
        guard !authority.contains("@") else { return .failure(.userinfo) }
        guard !authority.contains(":") else { return .failure(.port) }
        guard authority.lowercased() == "github.com" else { return .failure(.notGitHub) }
        guard afterSlashes.dropFirst(authority.count) == "/login/device", let url = URL(string: address) else {
            return .failure(.notDevicePage)
        }
        return .success(url)
    }
}
