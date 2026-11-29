// The C API from Go through cgo, against the mock backend (nothing touches the real machine).
//
//	CGO_CFLAGS="-I<crate>/include" CGO_LDFLAGS="-L<libdir> -lcu_ffi" go run .
//
// The test suite builds and runs this program when `go` is installed (tests/examples.rs).
package main

/*
#include <stdlib.h>
#include "computer_use.h"
*/
import "C"

import (
	"fmt"
	"os"
	"runtime"
	"strings"
	"unsafe"
)

// check turns a status code into a Go error carrying the library's code and message.
// The last error is per OS thread, so main pins this goroutine to its thread with
// runtime.LockOSThread; do the same in any goroutine that reads cu_last_error_*.
func check(status C.cu_status_t) error {
	if status == C.CU_OK {
		return nil
	}
	return fmt.Errorf("[%s] %s", C.GoString(C.cu_last_error_code()), C.GoString(C.cu_last_error_message()))
}

// take copies and frees a string the library returned.
func take(s *C.char) string {
	defer C.cu_string_free(s)
	return C.GoString(s)
}

func run() error {
	if uint32(C.cu_abi_version()) != uint32(C.CU_ABI_VERSION) {
		return fmt.Errorf("header and library disagree on the ABI version")
	}

	var computer *C.cu_computer_t
	if err := check(C.cu_computer_create_mock(&computer)); err != nil {
		return err
	}
	defer C.cu_computer_destroy(computer)

	// Observe: the text a model would see.
	var observation *C.cu_observation_t
	if err := check(C.cu_observe(computer, nil, &observation)); err != nil {
		return err
	}
	defer C.cu_observation_destroy(observation)
	var text *C.char
	if err := check(C.cu_observation_text(observation, C.CU_OBSERVE_OUTLINE, 0, false, &text)); err != nil {
		return err
	}
	outline := take(text)
	fmt.Print(outline)
	if !strings.Contains(outline, `[2] button "OK"`) {
		return fmt.Errorf("OK button missing from the observation")
	}

	// Act on "click 2", then type.
	if err := check(C.cu_observation_click(computer, observation, 2)); err != nil {
		return err
	}
	hello := C.CString("hello from Go")
	defer C.free(unsafe.Pointer(hello))
	if err := check(C.cu_type_text(computer, hello)); err != nil {
		return err
	}
	if err := check(C.cu_click(computer, 340, 415, C.CU_BUTTON_LEFT, 1, C.CU_MOD_NONE)); err != nil {
		return err
	}

	// Capture and read pixels in place.
	var frame *C.cu_frame_t
	if err := check(C.cu_capture(computer, nil, &frame)); err != nil {
		return err
	}
	defer C.cu_frame_destroy(frame)
	var info C.cu_frame_info_t
	if err := check(C.cu_frame_info(frame, &info)); err != nil {
		return err
	}
	pixels := unsafe.Slice((*byte)(unsafe.Pointer(info.data)), int(info.len))
	fmt.Printf("frame %dx%d, first pixel alpha %d\n", info.width, info.height, pixels[3])

	// Errors carry a stable code.
	missing := C.CString("no-such-element")
	defer C.free(unsafe.Pointer(missing))
	err := check(C.cu_element_press(computer, missing))
	if err == nil || !strings.HasPrefix(err.Error(), "[stale_element]") {
		return fmt.Errorf("expected a stale_element error, got %v", err)
	}
	fmt.Println("expected failure:", err)

	var events C.size_t
	if err := check(C.cu_mock_event_count(computer, &events)); err != nil {
		return err
	}
	if events != 5 { // press + type + (move, down, up)
		return fmt.Errorf("recorded %d events, expected 5", events)
	}
	return nil
}

func main() {
	runtime.LockOSThread()
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, "failed:", err)
		os.Exit(1)
	}
	fmt.Println("ok")
}
