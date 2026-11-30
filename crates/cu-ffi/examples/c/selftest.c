/*
 * Checks what a build of the library does with an internal panic, and that the mock-backed
 * flow functions work through the installed header: scripts/verify-install.sh builds and runs
 * this against the installed library (dynamic and static).
 *
 *   cc -std=c11 $(pkg-config --cflags computer_use) selftest.c $(pkg-config --libs computer_use)
 */
#include <computer_use.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call)                                                                        \
  do {                                                                                     \
    cu_status_t status_ = (call);                                                          \
    if (status_ != CU_OK) {                                                                \
      fprintf(stderr, "%s failed: [%s] %s\n", #call, cu_last_error_code(),                 \
              cu_last_error_message());                                                    \
      exit(1);                                                                             \
    }                                                                                      \
  } while (0)

int main(void) {
  if (cu_abi_version() != CU_ABI_VERSION) {
    fprintf(stderr, "header and library disagree on the ABI version\n");
    return 1;
  }
  printf("version %s, bridge %u, panic strategy: %s\n", cu_version(), cu_bridge_version(),
         cu_panic_aborts() ? "abort" : "unwind");
  if (cu_panic_aborts()) {
    /* Built with CU_FFI_PANIC=abort: a panic would end this process, so do not provoke one. */
    printf("ok\n");
    return 0;
  }

  cu_computer_t *computer = NULL;
  CHECK(cu_computer_create_mock(&computer));

  /* A panic inside the library comes back as a status; the process and the handle live on. */
  cu_status_t status = cu_selftest_panic();
  if (status != CU_ERR_PANIC || strcmp(cu_last_error_code(), "panic") != 0) {
    fprintf(stderr, "expected CU_ERR_PANIC, got %d [%s]\n", status, cu_last_error_code());
    return 1;
  }
  printf("contained: %s\n", cu_last_error_message());

  /* Act, settle and observe in one call, with a cancellation token nobody fires. */
  cu_cancel_t *cancel = NULL;
  cu_observer_t *observer = NULL;
  char *report = NULL;
  cu_observation_t *observation = NULL;
  cu_frame_t *frame = NULL;
  CHECK(cu_cancel_create(&cancel));
  CHECK(cu_observer_create("{\"ocr\":\"off\"}", &observer));
  CHECK(cu_step(computer, observer,
                "{\"actions\":[{\"type\":\"click\",\"at\":{\"x\":340,\"y\":415}}],"
                "\"settle\":{\"quiet_ms\":5,\"reaction_window_ms\":0,\"poll_ms\":1},"
                "\"wait_for\":{\"type\":\"element\",\"selector\":\"button[title=\\\"OK\\\"]\"},"
                "\"observe\":true}",
                cancel, &report, &observation, &frame));
  if (strstr(report, "\"effect\":\"no_change\"") == NULL || observation == NULL || frame == NULL) {
    fprintf(stderr, "unexpected step report: %s\n", report);
    return 1;
  }

  /* Draw the observation's marks on the settled frame and compare the two pictures. */
  cu_frame_t *marked = NULL;
  char *diff = NULL;
  uint64_t before = 0, after = 0;
  CHECK(cu_frame_annotate_observation(frame, observation, NULL, &marked));
  CHECK(cu_frame_content_hash(frame, &before));
  CHECK(cu_frame_content_hash(marked, &after));
  CHECK(cu_frame_diff_json(frame, marked, NULL, &diff));
  if (before == after || strstr(diff, "\"identical\":false") == NULL) {
    fprintf(stderr, "the overlay changed nothing: %s\n", diff);
    return 1;
  }
  printf("screen %016llx, with marks %016llx\n", (unsigned long long)before,
         (unsigned long long)after);

  /* A fired token cancels before any input is sent. */
  size_t events_before = 0, events_after = 0;
  CHECK(cu_mock_event_count(computer, &events_before));
  CHECK(cu_cancel_fire(cancel, "selftest"));
  status = cu_act_and_settle(computer, "[{\"type\":\"type_text\",\"text\":\"x\"}]", NULL, cancel,
                             NULL, NULL);
  CHECK(cu_mock_event_count(computer, &events_after));
  if (status != CU_ERR_CANCELLED || events_before != events_after) {
    fprintf(stderr, "expected CU_ERR_CANCELLED with no input, got %d\n", status);
    return 1;
  }

  cu_string_free(diff);
  cu_string_free(report);
  cu_frame_destroy(marked);
  cu_frame_destroy(frame);
  cu_observation_destroy(observation);
  cu_observer_destroy(observer);
  cu_cancel_destroy(cancel);
  cu_computer_destroy(computer);
  printf("ok\n");
  return 0;
}
