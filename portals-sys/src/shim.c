// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

// The portals core in C (portals-c/core) as this crate builds it: one core created here, on the heap, with its table of
// members, the C functions that wrap it for Rust, and the two functions that convert a frame between JSON text and the
// bytes that the core reads. The limits are set where the C files are compiled (build.rs), so Rust holds a pointer to
// the core and never looks inside. src/lib.rs declares these functions for Rust.
//
// The core calls back four functions that the caller provides once, along with its own context pointer: one sends a
// frame, one decides who may call, one handles an action, and one reports an event. None of them calls into the core.
//
// Every link carries frames for this side only, so there is nothing to listen for: the core responds with the ended
// frame to every connection frame of a connection it does not know.
#define _DEFAULT_SOURCE // glibc and musl declare getentropy only when a feature macro such as this one is defined
#include "portals.h"
#include "portals_json.h"
#include <stdlib.h>
#include <sys/random.h>
#include <unistd.h>

// The numbers by which Rust reads an event's type and a code. This line fails to compile if the
// header changes one of them.
typedef char numbers[PORTAL_CALL == 1 && PORTAL_REPLY == 2 && PORTAL_OPEN == 3 && PORTAL_CLOSE == 4 && PORTAL_OK == 0 && PORTAL_DENIED == 1 &&
                     PORTAL_UNKNOWN == 2 && PORTAL_FAILED == 3 && PORTAL_GONE == 4 && PORTAL_TIMEOUT == 5 ? 1 : -1];
// The bounds that Rust uses to size the buffer for a converted frame: the text converted from n bytes takes at most
// 15 * n bytes, and the bytes converted from n bytes of text take at most 3 * n. This line fails to compile if the
// header changes one of them.
typedef char bounds[PORTAL_JSON_TEXT_SIZE(1) == 15 && PORTAL_JSON_FRAME_SIZE(1) == 3 ? 1 : -1];

// Sends a frame on a link. The frame is the core's own buffer: the function must copy it before it returns.
typedef void (*portals_sys_send)(void *context, uint32_t link, const uint8_t *frame, size_t length);
// Returns whether `who` may call `action` of the name `name`. Called for every call to a name exposed here, starting
// with `@enter`.
typedef bool (*portals_sys_allow)(void *context, const uint8_t *name, size_t name_length, uint32_t who, const uint8_t *action,
                                  size_t action_length);
// Handles a call by `who` to `action` of the name `name` on a connection, with a payload (NULL if there is none). The
// function writes its reply into `room` if it fits in `capacity`: for code 0 the packed value, for another code the
// message as a packed string, or nothing. It stores the reply's length in `length` either way, and returns the code.
typedef uint32_t (*portals_sys_act)(void *context, const uint8_t *name, size_t name_length, const uint8_t *action, size_t action_length,
                                    uint32_t who, uint32_t connection, const uint8_t *payload, size_t payload_length, uint8_t *room,
                                    size_t capacity, size_t *length);
// Reports an event: a PORTAL_CALL into a visit of this side, a PORTAL_REPLY, a PORTAL_OPEN or a PORTAL_CLOSE, with the
// event's numbers, the name it concerns, the action a call specifies, and its body (NULL if there is none). The function
// copies what it receives before it returns, and the caller replies to a call with portals_sys_reply.
typedef void (*portals_sys_told)(void *context, uint32_t type, uint32_t connection, uint32_t index, const uint8_t *name,
                                 size_t name_length, uint32_t who, const uint8_t *action, size_t action_length, uint32_t code,
                                 const uint8_t *body, size_t body_length);

// A name exposed here. The core keeps the name, the description, the type and the actions by pointer, so all of them
// are stored here: the name in the `place`, the rest in one heap allocation.
typedef struct {
  char name[37]; // empty if this place is free
  void *kept;    // the actions, then the strings: the actions' names, the description and the type
} place;

// The core and its own data, in one block. The core comes first, so a pointer to it is a
// pointer to the block.
typedef struct {
  portals_core core;
  portals_sys_send send;
  portals_sys_allow allow;
  portals_sys_act act;
  portals_sys_told told;
  place places[PORTAL_MAX_EXPOSED];
  char entered[PORTAL_MAX_CONNECTIONS][37]; // the names this side entered, which the core keeps by pointer too
} block;

static void ether_send(uint32_t link, const uint8_t *frame, size_t length, portals_core *core) {
  ((block *)core)->send(getFromState(core, context), link, frame, length);
}

static bool allowed(const portal_event *call, portals_core *core) {
  return ((block *)core)->allow(getFromState(core, context), call->ref.name.at, call->ref.name.length, call->who, call->method.at,
                                call->method.length);
}

// Returns 32 random bits from the operating system. A system that provides none cannot run a core.
static uint32_t random32(void) {
  uint32_t bits;
  if (getentropy(&bits, sizeof bits) != 0) abort();
  return bits;
}

static const portal_api api = { .etherSend = ether_send, .etherListen = portal_unshared, .etherUnlisten = portal_unshared,
                                .allow = allowed, .random = random32, PORTAL_CBOR, PORTAL_OPERATIONS };

// Runs every action of every name. The core passes it the block as its context, and the caller replies through `act`.
static portal_code run(const portal_event *call, portal_writer *answer, const void *context) {
  const block *b = context;
  size_t length = 0;
  uint32_t code = b->act(getFromState(&b->core, context), call->ref.name.at, call->ref.name.length, call->method.at, call->method.length,
                         call->who, call->ref.connection, call->body.at, call->body.length, answer->bytes, answer->capacity, &length);
  answer->length = length; // beyond the capacity: it did not fit, and the core replies failed
  return code <= PORTAL_TIMEOUT ? (portal_code)code : PORTAL_FAILED;
}

// ── the core ─────────────────────────────────────────────────────────────────

// Returns NULL if there is not enough memory.
portals_core *portals_sys_new(void *context, portals_sys_send send, portals_sys_allow allow, portals_sys_act act,
                              portals_sys_told told) {
  block *b = calloc(1, sizeof *b);
  if (!b) return NULL;
  setInState(&b->core, api, &api);
  setInState(&b->core, context, context);
  b->send = send;
  b->allow = allow;
  b->act = act;
  b->told = told;
  return &b->core;
}

void portals_sys_free(portals_core *core) {
  block *b = (block *)core;
  if (!b) return;
  for (size_t i = 0; i < PORTAL_MAX_EXPOSED; i++) free(b->places[i].kept);
  free(b);
}

// The limits of this build: the number of names a core can expose at the same time, the number of connections at the
// same time, the largest frame it sends, and the bytes that a connection's unacknowledged entries may take.
struct portals_sys_limits {
  uint32_t names, connections, frame, queue;
};

struct portals_sys_limits portals_sys_limits(void) {
  return (struct portals_sys_limits){ PORTAL_MAX_EXPOSED, PORTAL_MAX_CONNECTIONS, PORTAL_FRAME_SIZE, PORTAL_QUEUE_SIZE };
}

// ── the hosting side ─────────────────────────────────────────────────────────

// Returns the place of the name `name` exposed here, or NULL.
static place *place_of(block *b, const char *name) {
  for (size_t i = 0; i < PORTAL_MAX_EXPOSED; i++)
    if (b->places[i].name[0] && !strcmp(b->places[i].name, name)) return &b->places[i];
  return NULL;
}

// Returns the bytes a string takes, including its terminating NUL, or 0 for NULL.
static size_t room_for(const char *text) {
  return text ? strlen(text) + 1 : 0;
}

// Copies a string to `*at` and moves `*at` past it. NULL stays NULL.
static const char *keep(char **at, const char *text) {
  if (!text) return NULL;
  size_t size = strlen(text) + 1;
  const char *kept = memcpy(*at, text, size);
  *at += size;
  return kept;
}

static void forget(place *p) {
  free(p->kept);
  p->kept = NULL;
  p->name[0] = 0;
}

// Exposes actions under a name: the name, a description (or NULL), its type (or NULL), and the names of its actions,
// each handled through `act`. Every string is copied. Returns false if the name is not an id, it is already exposed,
// no place is free, or there is not enough memory.
bool portals_sys_expose(portals_core *core, const char *name, const char *description, const char *type, const char *const *actions,
                        size_t count) {
  block *b = (block *)core;
  place *p = NULL;
  size_t length = strlen(name), size = count * sizeof(portal_action) + room_for(description) + room_for(type);
  for (size_t i = 0; i < count; i++) size += room_for(actions[i]);
  for (size_t i = 0; !p && i < PORTAL_MAX_EXPOSED; i++)
    if (!b->places[i].name[0]) p = &b->places[i];
  // One byte more than the strings take, so that malloc is never asked for 0 bytes: malloc(0) may return NULL.
  if (length - 1u >= sizeof b->places->name - 1 || place_of(b, name) || !p || !(p->kept = malloc(size + 1))) return false;
  portal_action *list = p->kept;
  char *at = (char *)(list + count);
  for (size_t i = 0; i < count; i++) list[i] = (portal_action){ keep(&at, actions[i]), run };
  const char *words = keep(&at, description);
  const char *kind = keep(&at, type);
  memcpy(p->name, name, length + 1);
  if (portal_expose(core, p->name, words, (portal_actions){ kind, list, count, NULL }, b)) return true;
  forget(p);
  return false;
}

// Removes an exposed name. Its visitors receive the ended frame, and no event is reported.
void portals_sys_unexpose(portals_core *core, const char *name) {
  place *p = place_of((block *)core, name);
  if (!p) return;
  portal_unexpose(core, p->name);
  forget(p);
}

// ── frames in ────────────────────────────────────────────────────────────────

// Returns the connection that a handle refers to, while it is open, or NULL.
static const portal_connection *held(portals_core *core, uint32_t handle) {
  for (size_t i = 0; handle && i < PORTAL_MAX_CONNECTIONS; i++) {
    const portal_connection *c = &getFromState(core, connections)[i];
    if (getFromState(c, handle) == handle) return c;
  }
  return NULL;
}

// Passes one event to the caller's `told`. A call to a name exposed with no actions gets the reply unknown immediately:
// a name exposed here replies only through its actions. A call always arrives on an open connection.
static void tell(const portal_event *event, portals_core *core) {
  if (event->type == PORTAL_CALL && getFromState(held(core, event->ref.connection), hosted)) {
    portal_fail(core, &event->ref, PORTAL_UNKNOWN, NULL);
    return;
  }
  ((block *)core)->told(getFromState(core, context), event->type, event->ref.connection, event->ref.index, event->ref.name.at,
                        event->ref.name.length, event->who, event->method.at, event->method.length, event->code, event->body.at,
                        event->body.length);
}

// Processes a whole frame that arrived on a link, with the sender's identity as reported by the ether. `only_responds` is
// true if this side can send on the link only in the response to a frame that arrives.
void portals_sys_arrive(portals_core *core, uint32_t link, uint32_t who, const uint8_t *frame, size_t length, bool only_responds) {
  portal_arrival arrival = portal_arrive(link, who, frame, length);
  arrival.piece.only_responds = only_responds;
  portal_event event;
  while (portal_next(core, &arrival, &event)) tell(&event, core);
}

// Handles a link that has ended: every connection on it ends with gone and the message `why` (NULL for none), and
// nothing is sent for it.
void portals_sys_link_ended(portals_core *core, uint32_t link, const char *why) {
  portal_link_ended(core, link, why, tell);
}

// Handles a medium that has closed: every connection ends as in portals_sys_link_ended, whatever its link is.
void portals_sys_medium_closed(portals_core *core, const char *why) {
  for (size_t i = 0; i < PORTAL_MAX_CONNECTIONS; i++) {
    const portal_connection *c = &getFromState(core, connections)[i];
    if (getFromState(c, handle)) portal_link_ended(core, getFromState(c, link), why, tell);
  }
}

void portals_sys_flush(portals_core *core) {
  portal_flush(core);
}

void portals_sys_tick(portals_core *core) {
  portal_tick(core);
}

// Marks the entries that are not acknowledged on a link to be resent at the next flush. It does what portals_sys_tick does
// for every link, but it is no tick: no visitor becomes quiet by it.
void portals_sys_resend(portals_core *core, uint32_t link) {
  for (size_t i = 0; i < PORTAL_MAX_CONNECTIONS; i++) {
    portal_connection *c = &getFromState(core, connections)[i];
    if (getFromState(c, handle) && getFromState(c, link) == link && getFromState(c, count)) setInState(c, dirty, true);
  }
}

// ── the visiting side ────────────────────────────────────────────────────────

// Enters what another core exposes under `name`, over a link. The name is stored in a buffer that no connection of the
// core points to. Returns 0 if the name is not an id, or no connection slot is free.
uint32_t portals_sys_open(portals_core *core, const char *name, uint32_t link) {
  block *b = (block *)core;
  size_t length = strlen(name);
  if (length - 1u >= sizeof *b->entered - 1) return 0;
  for (size_t i = 0; i < PORTAL_MAX_CONNECTIONS; i++) {
    char *room = b->entered[i];
    bool used = false;
    for (size_t j = 0; j < PORTAL_MAX_CONNECTIONS; j++) {
      const portal_connection *c = &getFromState(core, connections)[j];
      used = used || (getFromState(c, handle) && getFromState(c, name).at == (const uint8_t *)room);
    }
    if (used) continue;
    memcpy(room, name, length + 1);
    return portal_open(core, room, link);
  }
  return 0;
}

// Queues a call of `action`, with a packed payload (NULL if there is none). Returns its index, which the reply will
// carry, or 0 if it could not be queued or the connection has ended.
uint32_t portals_sys_call(portals_core *core, uint32_t connection, const char *action, const uint8_t *payload, size_t payload_length) {
  return portal_call(core, connection, action, (portal_bytes){ payload, payload_length });
}

// Replies to a call from the host into a visit of this side, written as `act` writes a reply: for code 0 the packed
// value, for another code the message as a packed string, or no bytes for none. Returns true if the core accepted it,
// or the connection has ended. Returns false if it did not fit while entries of this side are waiting to be
// acknowledged, and the connection is still open: nothing was queued, and the caller must reply again later.
bool portals_sys_reply(portals_core *core, uint32_t connection, uint32_t index, uint32_t code, const uint8_t *answer, size_t length) {
  portal_ref ref = { connection, index, PORTAL_NONE };
  portal_reader message = portal_reader_of((portal_bytes){ answer, length });
  portal_bytes body = code ? portal_read_bytes(&message, PORTAL_TEXT) : (portal_bytes){ answer, length };
  portal_code ends = code <= PORTAL_TIMEOUT ? (portal_code)code : PORTAL_FAILED;
  return getFromState(core, api)->reply(&ref, ends, body.length ? body : PORTAL_NONE, core) || !held(core, connection);
}

// Ends a connection from this side, with the ended frame and gone. No event is reported.
void portals_sys_close(portals_core *core, uint32_t connection) {
  portal_close(core, connection);
}

// ── frames as JSON text ──────────────────────────────────────────────────────
// Neither function uses a core: portals_json.h describes both conversions.

// Converts a frame that arrived as JSON text into the bytes that the core reads, with portal_json_to_frame. The bytes
// are written into `buffer`, up to `capacity`, and their full length is stored in `length`: the result is complete if
// `*length <= capacity`. Returns false if the text is not a frame.
bool portals_sys_json_to_frame(const uint8_t *text, size_t text_length, uint8_t *buffer, size_t capacity, size_t *length) {
  portal_writer frame = { buffer, capacity, 0 };
  bool ok = portal_json_to_frame((portal_bytes){ text, text_length }, &frame);
  *length = frame.length;
  return ok;
}

// Converts a frame that the core built into JSON text, with portal_frame_to_json. The text is written into `buffer`,
// up to `capacity`, and its full length is stored in `length`: the result is complete if `*length <= capacity`. Returns
// false if the frame has no JSON form.
bool portals_sys_frame_to_json(const uint8_t *frame, size_t frame_length, uint8_t *buffer, size_t capacity, size_t *length) {
  portal_writer text = { buffer, capacity, 0 };
  bool ok = portal_frame_to_json((portal_bytes){ frame, frame_length }, &text);
  *length = text.length;
  return ok;
}
