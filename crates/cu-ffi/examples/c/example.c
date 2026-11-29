/*
 * A complete tour of the C API against the mock backend: nothing here touches the real
 * machine. Build (see README.md):
 *
 *   cc -std=c11 -I include examples/c/example.c -L <libdir> -lcu_ffi -o example
 *
 * The test suite compiles and runs this file (tests/examples.rs).
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "computer_use.h"

/* Abort with the library's own description of what went wrong. */
#define CHECK(call)                                                                  \
  do {                                                                               \
    cu_status_t status_ = (call);                                                    \
    if (status_ != CU_OK) {                                                          \
      fprintf(stderr, "%s:%d: %s failed: [%s] %s\n", __FILE__, __LINE__, #call,      \
              cu_last_error_code(), cu_last_error_message());                        \
      exit(1);                                                                       \
    }                                                                                \
  } while (0)

#define EXPECT(condition)                                                            \
  do {                                                                               \
    if (!(condition)) {                                                              \
      fprintf(stderr, "%s:%d: expectation failed: %s\n", __FILE__, __LINE__, #condition); \
      exit(1);                                                                       \
    }                                                                                \
  } while (0)

int main(void) {
  /* The header you compiled against and the library you loaded must agree. */
  EXPECT(cu_abi_version() == CU_ABI_VERSION);
  printf("computer-use %s (ABI %u)\n", cu_version(), cu_abi_version());

  cu_computer_t *computer = NULL;
  CHECK(cu_computer_create_mock(&computer));

  /* Displays: size the array with a first call, or just pass a big enough one. */
  cu_display_t displays[8];
  size_t display_count = 0;
  CHECK(cu_displays(computer, displays, 8, &display_count));
  EXPECT(display_count == 1 && displays[0].is_main);
  printf("display %u: %.0fx%.0f @%.0fx\n", displays[0].id, displays[0].bounds.width,
         displays[0].bounds.height, displays[0].scale);

  /* Capture, look at pixels without copying them, encode a thumbnail. */
  cu_frame_t *frame = NULL;
  CHECK(cu_capture(computer, NULL, &frame));
  cu_frame_info_t info;
  CHECK(cu_frame_info(frame, &info));
  EXPECT(info.width == 2560 && info.height == 1600 && info.format == CU_PIXEL_FORMAT_BGRA8);
  const uint8_t *pixel = info.data + 10 * info.stride + 20 * 4; /* x = 20, y = 10 */
  printf("frame %ux%u, pixel(20,10) = B%u G%u R%u A%u\n", info.width, info.height, pixel[0],
         pixel[1], pixel[2], pixel[3]);
  EXPECT(pixel[0] == 20 && pixel[1] == 10 && pixel[3] == 255);

  cu_buffer_t png = {0};
  CHECK(cu_frame_encode(frame, CU_IMAGE_PNG, 0, 320, &png));
  EXPECT(png.len > 8 && memcmp(png.data, "\x89PNG\r\n\x1a\n", 8) == 0);
  printf("png thumbnail: %zu bytes\n", png.len);
  cu_buffer_free(&png);
  cu_buffer_free(&png); /* harmless: the first call reset the struct */
  cu_frame_destroy(frame);

  /* What a language model would be shown: numbered, actionable elements. */
  cu_observation_t *observation = NULL;
  CHECK(cu_observe(computer, NULL, &observation));
  char *text = NULL;
  CHECK(cu_observation_text(observation, CU_OBSERVE_OUTLINE, 0, false, &text));
  printf("--- observation ---\n%s-------------------\n", text);
  EXPECT(strstr(text, "[2] button \"OK\"") != NULL);
  cu_string_free(text);

  /* The model answers "click 2": resolved to an accessibility press, no mouse movement. */
  CHECK(cu_observation_click(computer, observation, 2));
  cu_observation_destroy(observation);

  /* Or find elements yourself with a selector. */
  cu_matches_t *matches = NULL;
  CHECK(cu_query(computer, "textfield", &matches));
  size_t match_count = 0;
  CHECK(cu_matches_count(matches, &match_count));
  EXPECT(match_count == 1);
  cu_match_t field;
  CHECK(cu_matches_get(matches, 0, &field));
  printf("found %s \"%s\" at (%.0f, %.0f), id %s\n", field.role, field.label, field.center.x,
         field.center.y, field.element_id);
  CHECK(cu_element_set_value(computer, field.element_id, "Ada"));
  cu_matches_destroy(matches); /* invalidates field.element_id and friends */

  /* Raw input, typed and as JSON. */
  CHECK(cu_click(computer, 340.0, 415.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE));
  CHECK(cu_type_text(computer, "hello"));
  CHECK(cu_key(computer, "cmd+s"));
  CHECK(cu_perform(computer, "{\"type\":\"scroll\",\"dy\":120}"));

  size_t completed = 0;
  CHECK(cu_perform_batch(computer,
                         "[{\"type\":\"key\",\"chord\":\"tab\"},"
                         "{\"type\":\"type_text\",\"text\":\"world\"}]",
                         true, NULL, &completed));
  EXPECT(completed == 2);

  /* Errors: a status code, plus a stable code string and a message for this thread. */
  cu_status_t status = cu_element_press(computer, "no-such-element");
  EXPECT(status == CU_ERR_STALE_ELEMENT);
  EXPECT(strcmp(cu_last_error_code(), "stale_element") == 0);
  printf("expected failure: [%s] %s\n", cu_last_error_code(), cu_last_error_message());
  EXPECT(cu_mouse_move(NULL, 0.0, 0.0) == CU_ERR_INVALID_ARGUMENT);

  /* Apps and windows. */
  int32_t pid = 0;
  CHECK(cu_frontmost_app_pid(computer, &pid));
  char *windows = NULL;
  CHECK(cu_windows_json(computer, &windows));
  printf("frontmost pid %d, windows: %s\n", pid, windows);
  cu_string_free(windows);

  /* The mock recorded everything that would have been sent to the machine. */
  size_t events = 0;
  CHECK(cu_mock_event_count(computer, &events));
  printf("%zu input events recorded\n", events);
  EXPECT(events == 12);

  cu_computer_destroy(computer);
  puts("ok");
  return 0;
}
