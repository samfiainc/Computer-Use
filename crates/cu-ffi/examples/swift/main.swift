// The C API from Swift, against the mock backend (nothing touches the real machine).
//
//   swiftc -I include -L <libdir> -lcu_ffi examples/swift/main.swift -o example
//
// `include/module.modulemap` is what makes `import ComputerUse` work.
// The test suite compiles and runs this file (tests/examples.rs).
import ComputerUse
import Foundation

struct ComputerUseError: Error, CustomStringConvertible {
    let code: String
    let message: String
    var description: String { "[\(code)] \(message)" }
}

/// Turn a status code into a Swift error carrying the library's code and message.
func check(_ status: cu_status_t) throws {
    guard status != CU_OK else { return }
    throw ComputerUseError(
        code: String(cString: cu_last_error_code()),
        message: String(cString: cu_last_error_message()))
}

/// Take ownership of a string the library returned.
func take(_ pointer: UnsafeMutablePointer<CChar>?) -> String {
    guard let pointer else { return "" }
    defer { cu_string_free(pointer) }
    return String(cString: pointer)
}

/// A small RAII wrapper: the handle is destroyed when the object goes away.
final class Computer {
    let handle: OpaquePointer

    static func mock() throws -> Computer {
        var handle: OpaquePointer?
        try check(cu_computer_create_mock(&handle))
        return Computer(handle: handle!)
    }

    private init(handle: OpaquePointer) { self.handle = handle }
    deinit { cu_computer_destroy(handle) }

    func observe() throws -> String {
        var observation: OpaquePointer?
        try check(cu_observe(handle, nil, &observation))
        defer { cu_observation_destroy(observation) }
        var text: UnsafeMutablePointer<CChar>?
        try check(cu_observation_text(observation, cu_observe_format_t(CU_OBSERVE_OUTLINE), 0, false, &text))
        return take(text)
    }

    func click(x: Double, y: Double) throws {
        try check(cu_click(handle, x, y, cu_button_t(CU_BUTTON_LEFT), 1, cu_modifiers_t(CU_MOD_NONE)))
    }

    func type(_ text: String) throws { try check(cu_type_text(handle, text)) }

    func key(_ chord: String) throws { try check(cu_key(handle, chord)) }

    /// Element id and centre of the first element matching `selector`.
    func find(_ selector: String) throws -> (id: String, center: cu_point_t)? {
        var matches: OpaquePointer?
        try check(cu_query(handle, selector, &matches))
        defer { cu_matches_destroy(matches) }
        var count = 0
        try check(cu_matches_count(matches, &count))
        guard count > 0 else { return nil }
        var match = cu_match_t()
        try check(cu_matches_get(matches, 0, &match))
        // The strings are borrowed from `matches`: copy them before it is destroyed.
        return (String(cString: match.element_id), match.center)
    }

    func press(_ elementID: String) throws { try check(cu_element_press(handle, elementID)) }

    func screenshotPNG(maxDimension: UInt32) throws -> Data {
        var frame: OpaquePointer?
        try check(cu_capture(handle, nil, &frame))
        defer { cu_frame_destroy(frame) }
        var buffer = cu_buffer_t()
        try check(cu_frame_encode(frame, cu_image_format_t(CU_IMAGE_PNG), 0, maxDimension, &buffer))
        defer { cu_buffer_free(&buffer) }
        return Data(bytes: buffer.data!, count: buffer.len)
    }

    var recordedEventCount: Int {
        var count = 0
        _ = cu_mock_event_count(handle, &count)
        return count
    }
}

do {
    precondition(cu_abi_version() == UInt32(CU_ABI_VERSION), "header and library disagree")
    let computer = try Computer.mock()

    let observation = try computer.observe()
    print(observation, terminator: "")
    precondition(observation.contains("[2] button \"OK\""))

    guard let ok = try computer.find("button[title=\"OK\"]") else { fatalError("no OK button") }
    print("OK button \(ok.id) at (\(ok.center.x), \(ok.center.y))")
    try computer.press(ok.id)
    try computer.click(x: ok.center.x, y: ok.center.y)
    try computer.type("hello from Swift")
    try computer.key("cmd+s")

    let png = try computer.screenshotPNG(maxDimension: 320)
    precondition(png.starts(with: [0x89, 0x50, 0x4E, 0x47]))
    print("png thumbnail: \(png.count) bytes")

    do {
        try computer.press("no-such-element")
        fatalError("pressing a missing element should fail")
    } catch let error as ComputerUseError {
        precondition(error.code == "stale_element")
        print("expected failure: \(error)")
    }

    // press + (move, down, up) + type + (key down, key up)
    precondition(computer.recordedEventCount == 7, "recorded \(computer.recordedEventCount)")
    print("ok")
} catch {
    print("failed: \(error)")
    exit(1)
}
