import Foundation

/// Looks up a text in the user's language. The app reads its String Catalog; the tests give
/// the key back.
public protocol TextSource: AnyObject {
    func get(_ key: String) -> String
}

public extension TextSource {
    /// The text `key` with `{0}`, `{1}` and so on filled in from `args`, in order.
    func format(_ key: String, _ args: CustomStringConvertible...) -> String {
        Format.fill(get(key), args.map(\.description))
    }
}

/// The texts of the app's String Catalog, as the bundle compiled them, in the language
/// `InterfaceLanguage` picks from the user's preferred languages.
public final class BundleText: TextSource {
    private let bundle: Bundle
    /// The table of the language picked, and English's, for a text the table lacks.
    private let table: Bundle?
    private let english: Bundle?

    /// The catalog's code of the language the texts are in.
    public let language: String

    public init(bundle: Bundle = .main, preferred: [String] = Locale.preferredLanguages) {
        self.bundle = bundle
        language = InterfaceLanguage.resolve(preferred)
        func lproj(_ code: String) -> Bundle? {
            bundle.path(forResource: code, ofType: "lproj").flatMap(Bundle.init(path:))
        }
        table = lproj(language)
        english = lproj("en")
    }

    public func get(_ key: String) -> String {
        // A sentinel that no text is, so a missing text is told from one that equals its key.
        let missing = "\u{0}"
        for source in [table, english].compactMap({ $0 }) {
            let text = source.localizedString(forKey: key, value: missing, table: "Localizable")
            if text != missing {
                return text
            }
        }
        return bundle.localizedString(forKey: key, value: key, table: "Localizable")
    }
}

/// Keeps Korean words whole when a text wraps. Korean puts spaces between words, and a Korean
/// reader expects a line to end only at one, as CSS `word-break: keep-all` does on the web.
/// SwiftUI's Text offers no such option and follows the Unicode line breaking rules (UAX #14),
/// which allow a break between any two Hangul syllables. A word joiner (U+2060), which forbids a
/// break and takes no space, between the characters of a word that has Hangul leaves the spaces
/// as the only places to break. Text without Hangul is returned as it is. Only what a view draws
/// gets the joiners (see `RowLabel` and `Note`); the strings the app looks up, copies, logs or
/// names a control with stay plain.
public enum KoreanWords {
    public static let joiner: Character = "\u{2060}"

    private static func isHangul(_ c: Character) -> Bool {
        c.unicodeScalars.contains { s in
            (0xAC00...0xD7A3).contains(s.value) || (0x1100...0x11FF).contains(s.value)
                || (0x3130...0x318F).contains(s.value)
        }
    }

    private static func isWord(_ c: Character) -> Bool { isHangul(c) || c.isLetter || c.isNumber }

    public static func keep(_ text: String) -> String {
        guard text.contains(where: isHangul) else { return text }
        var out = ""
        var previous: Character?
        for c in text {
            if let p = previous, isHangul(p) || isHangul(c), isWord(p), isWord(c) {
                out.append(joiner)
            }
            out.append(c)
            previous = c
        }
        return out
    }

    /// `text` without the joiners `keep` added, for text that leaves the window.
    public static func strip(_ text: String) -> String { text.replacingOccurrences(of: "\u{2060}", with: "") }
}

public enum Format {
    /// Fills `{0}`, `{1}` and so on in `template` with `args`. The catalog keeps the
    /// placeholders the Windows app's texts use, so both apps say the same in both languages.
    public static func fill(_ template: String, _ args: [String]) -> String {
        var text = template
        for (index, arg) in args.enumerated() {
            text = text.replacingOccurrences(of: "{\(index)}", with: arg)
        }
        return text
    }

    private static func decimal(_ value: Double, digits: Int, locale: Locale) -> String {
        let formatter = NumberFormatter()
        formatter.locale = locale
        formatter.numberStyle = .decimal
        formatter.usesGroupingSeparator = false
        formatter.minimumFractionDigits = digits
        formatter.maximumFractionDigits = digits
        return formatter.string(from: NSNumber(value: value)) ?? String(value)
    }

    /// A size in KiB as MB below 1 GB and as GB above, in the user's number format.
    public static func size(_ kb: UInt64, locale: Locale = .current) -> String {
        let mb = Double(kb) / 1024.0
        return mb >= 1024
            ? "\(decimal(mb / 1024.0, digits: 2, locale: locale)) GB"
            : "\(decimal(mb, digits: 1, locale: locale)) MB"
    }

    /// What went wrong, in the user's language, with what dsa said after it.
    public static func problem(_ text: TextSource, _ error: Error) -> String {
        if let dsa = error as? DsaError {
            let key: String
            switch dsa.problem {
            case .cliMissing: key = "Problem_CliMissing"
            case .serviceUnreachable: key = "Problem_ServiceUnreachable"
            case .unreadable: key = "Problem_Unreadable"
            case .refused: key = "Problem_Refused"
            }
            return "\(text.get(key)) (\(dsa.detail))"
        }
        return "\(text.get("Problem_Refused")) (\(error.localizedDescription))"
    }
}
