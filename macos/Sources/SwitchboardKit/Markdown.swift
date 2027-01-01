import Foundation

/// The block structure of an agent's reply. SwiftUI renders only inline Markdown, so blocks are split here.
public enum MarkdownBlock: Equatable, Sendable {
    public struct Item: Equatable, Sendable {
        public var marker: String
        public var depth: Int
        public var text: String
    }

    case paragraph(String)
    case heading(level: Int, text: String)
    case list([Item])
    case code(language: String, text: String)
    case quote(String)
    case table(header: [String], rows: [[String]])
    case rule

    public static func parse(_ source: String) -> [MarkdownBlock] {
        var blocks: [MarkdownBlock] = []
        var paragraph: [String] = []
        var items: [Item] = []
        var quote: [String] = []
        let lines = source.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: "\n")

        func flush() {
            if !paragraph.isEmpty { blocks.append(.paragraph(paragraph.joined(separator: "\n"))) }
            if !items.isEmpty { blocks.append(.list(items)) }
            if !quote.isEmpty { blocks.append(.quote(quote.joined(separator: "\n"))) }
            (paragraph, items, quote) = ([], [], [])
        }

        var index = 0
        while index < lines.count {
            let line = lines[index]
            let text = line.trimmingCharacters(in: .whitespaces)
            index += 1
            if text.hasPrefix("```") || text.hasPrefix("~~~") {
                flush()
                let fence = String(text.prefix(3))
                let indent = line.prefix { $0 == " " }.count
                var code: [String] = []
                while index < lines.count, !lines[index].trimmingCharacters(in: .whitespaces).hasPrefix(fence) {
                    var inner = Substring(lines[index])
                    for _ in 0..<indent where inner.first == " " { inner = inner.dropFirst() }
                    code.append(String(inner))
                    index += 1
                }
                index += 1
                blocks.append(.code(language: String(text.dropFirst(3)).trimmingCharacters(in: .whitespaces), text: code.joined(separator: "\n")))
            } else if text.isEmpty {
                flush()
            } else if let heading = heading(text) {
                flush()
                blocks.append(heading)
            } else if ["---", "***", "___"].contains(text) {
                flush()
                blocks.append(.rule)
            } else if text.hasPrefix("|"), index < lines.count, isDivider(lines[index]) {
                flush()
                let header = cells(text)
                var rows: [[String]] = []
                index += 1
                while index < lines.count, lines[index].trimmingCharacters(in: .whitespaces).hasPrefix("|") {
                    let row = cells(lines[index])
                    rows.append(header.indices.map { $0 < row.count ? row[$0] : "" })
                    index += 1
                }
                blocks.append(.table(header: header, rows: rows))
            } else if let item = item(line) {
                if !paragraph.isEmpty || !quote.isEmpty { flush() }
                items.append(item)
            } else if text.hasPrefix(">") {
                if !paragraph.isEmpty || !items.isEmpty { flush() }
                quote.append(String(text.dropFirst()).trimmingCharacters(in: .whitespaces))
            } else if !items.isEmpty, line.hasPrefix(" ") {
                items[items.count - 1].text += " " + text
            } else {
                if !items.isEmpty || !quote.isEmpty { flush() }
                paragraph.append(text)
            }
        }
        flush()
        return blocks
    }

    private static func heading(_ text: String) -> MarkdownBlock? {
        let level = text.prefix { $0 == "#" }.count
        guard (1...6).contains(level), text.dropFirst(level).first == " " else { return nil }
        return .heading(level: level, text: String(text.dropFirst(level + 1)))
    }

    private static func item(_ line: String) -> Item? {
        let indent = line.prefix { $0 == " " || $0 == "\t" }.count
        var rest = line.dropFirst(indent)
        var marker: String
        if let first = rest.first, "-*+".contains(first), rest.dropFirst().first == " " {
            marker = "•"
            rest = rest.dropFirst(2)
        } else {
            let digits = rest.prefix { $0.isASCII && $0.isNumber }
            let after = rest.dropFirst(digits.count)
            guard (1...4).contains(digits.count), after.first == "." || after.first == ")", after.dropFirst().first == " " else { return nil }
            marker = "\(digits)."
            rest = after.dropFirst(2)
        }
        if rest.hasPrefix("[ ] ") { (marker, rest) = ("☐", rest.dropFirst(4)) }
        if rest.hasPrefix("[x] ") || rest.hasPrefix("[X] ") { (marker, rest) = ("☑", rest.dropFirst(4)) }
        return Item(marker: marker, depth: min(indent / 2, 4), text: String(rest))
    }

    private static func isDivider(_ line: String) -> Bool {
        let text = line.trimmingCharacters(in: .whitespaces)
        return text.hasPrefix("|") && text.contains("-") && text.allSatisfy { "|-: ".contains($0) }
    }

    private static func cells(_ line: String) -> [String] {
        var text = Substring(line.trimmingCharacters(in: .whitespaces))
        if text.hasPrefix("|") { text = text.dropFirst() }
        if text.hasSuffix("|") { text = text.dropLast() }
        return text.split(separator: "|", omittingEmptySubsequences: false).map { $0.trimmingCharacters(in: .whitespaces) }
    }
}
