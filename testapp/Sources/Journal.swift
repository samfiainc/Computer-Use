import AppKit

/// Clocks used in every journal record.
///
/// `mono` is `CLOCK_UPTIME_RAW` in nanoseconds: the same timebase as `mach_absolute_time`,
/// `NSEvent.timestamp`, `CACurrentMediaTime` and `CGEventGetTimestamp`, so a client can compare
/// it directly with timestamps it took itself when it posted an event.
enum Clock {
    @inline(__always) static func monoNs() -> UInt64 { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
    @inline(__always) static func wallNs() -> UInt64 { clock_gettime_nsec_np(CLOCK_REALTIME) }
    /// Converts an uptime in seconds (`NSEvent.timestamp`, `CADisplayLink.timestamp`) to ns.
    static func ns(fromUptime s: TimeInterval) -> UInt64 { s > 0 ? UInt64((s * 1e9).rounded()) : 0 }
}

/// Small helpers around `JSONSerialization` that never throw and never produce invalid JSON.
enum JSON {
    static func encode(_ obj: Any, pretty: Bool = false) -> String {
        var opts: JSONSerialization.WritingOptions = [.sortedKeys, .withoutEscapingSlashes]
        if pretty { opts.insert(.prettyPrinted) }
        guard JSONSerialization.isValidJSONObject(obj),
              let d = try? JSONSerialization.data(withJSONObject: obj, options: opts)
        else { return "{\"ok\":false,\"error\":\"internal: unencodable response\"}" }
        return String(decoding: d, as: UTF8.self)
    }

    static func decodeObject(_ data: Data) -> [String: Any]? {
        (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    static func num(_ v: Double) -> Any { v.isFinite ? v : NSNull() }
    static func num(_ v: CGFloat) -> Any { num(Double(v)) }
    static func opt(_ v: Any?) -> Any { v ?? NSNull() }

    /// A rect as `{x, y, width, height}` (the shape of `cu_core::Rect`).
    static func rect(_ r: NSRect) -> [String: Any] {
        ["x": num(r.minX), "y": num(r.minY), "width": num(r.width), "height": num(r.height)]
    }

    static func rect(_ r: NSRect?) -> Any { r.map { rect($0) } ?? NSNull() }
}

struct JournalEntry {
    let seq: UInt64
    let type: String
    let id: String?
    let line: String
}

/// Which entries a `read` / `wait` / `subscribe` wants.
struct JournalFilter {
    var types: Set<String>?
    var id: String?

    init(_ req: [String: Any]) {
        if let t = req["types"] as? [String] { types = Set(t) }
        if let t = req["type"] as? String { types = [t] }
        id = req["id"] as? String
    }

    func matches(_ e: JournalEntry) -> Bool {
        if let types, !types.contains(e.type) { return false }
        if let id, e.id != id { return false }
        return true
    }
}

/// Append-only, thread-safe event log. Sequence numbers are strictly increasing for the life
/// of the process and are never reused, even across `clear`.
final class Journal {
    static let shared = Journal()

    private let cond = NSCondition()
    private var entries: [JournalEntry] = []
    private var nextSeq: UInt64 = 1
    private var dropped: UInt64 = 0
    private let capacity = 100_000

    /// While true (main thread, during reset/layout dumps) `log` records nothing.
    var suppressed = false
    /// Called after every append, on the appending thread.
    var observer: ((JournalEntry) -> Void)?

    @discardableResult
    func log(_ type: String, _ fields: [String: Any] = [:]) -> UInt64 {
        if suppressed { return 0 }
        var obj = fields
        obj["type"] = type
        obj["t_ns"] = Clock.monoNs()
        obj["wall_ns"] = Clock.wallNs()
        cond.lock()
        let seq = nextSeq
        nextSeq += 1
        obj["seq"] = seq
        let entry = JournalEntry(seq: seq, type: type, id: fields["id"] as? String, line: JSON.encode(obj))
        entries.append(entry)
        if entries.count > capacity + capacity / 10 {
            let n = entries.count - capacity
            entries.removeFirst(n)
            dropped += UInt64(n)
        }
        cond.broadcast()
        cond.unlock()
        observer?(entry)
        return seq
    }

    @discardableResult
    func clear() -> Int {
        cond.lock()
        defer { cond.unlock() }
        let n = entries.count
        entries.removeAll(keepingCapacity: true)
        return n
    }

    var lastSeq: UInt64 {
        cond.lock()
        defer { cond.unlock() }
        return nextSeq - 1
    }

    /// Index of the first entry with `seq > since`. Entries always hold a contiguous seq range.
    private func startIndex(after since: UInt64) -> Int {
        guard let first = entries.first?.seq else { return 0 }
        if since < first { return 0 }
        return min(entries.count, Int(since - first + 1))
    }

    func read(since: UInt64, limit: Int, filter: JournalFilter) -> (lines: [String], lastSeq: UInt64, dropped: UInt64, more: Bool) {
        cond.lock()
        defer { cond.unlock() }
        var out: [String] = []
        var more = false
        var i = startIndex(after: since)
        while i < entries.count {
            let e = entries[i]
            if filter.matches(e) {
                if out.count == limit { more = true; break }
                out.append(e.line)
            }
            i += 1
        }
        return (out, nextSeq - 1, dropped, more)
    }

    /// Blocks until there are matching entries with `seq > since` (returns up to `limit` of them)
    /// or the deadline passes (returns an empty array). `cursor` is advanced past every entry
    /// examined, matching or not.
    func next(after cursor: inout UInt64, filter: JournalFilter, limit: Int, deadline: Date) -> [JournalEntry] {
        cond.lock()
        defer { cond.unlock() }
        while true {
            var out: [JournalEntry] = []
            var i = startIndex(after: cursor)
            while i < entries.count && out.count < limit {
                let e = entries[i]
                cursor = e.seq
                if filter.matches(e) { out.append(e) }
                i += 1
            }
            if !out.isEmpty { return out }
            if !cond.wait(until: deadline) { return [] }
        }
    }
}
