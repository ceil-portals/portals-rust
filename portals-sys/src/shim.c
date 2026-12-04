// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

// The portals core in C (portals-c/core) as this crate builds it: one core made here, on the heap, with its table of
// members, and plain functions over it for Rust. The limits are set where the C files are compiled (build.rs), so
// Rust holds a pointer to the core and never looks inside. src/lib.rs declares these functions for Rust.
//
// What the core calls back are four functions of the program's, given once with one pointer of its own: how a frame
// leaves, who may call, what answers an action, and what happened. None of them calls into the core.
//
// Every link carries the frames of this side alone, so there is nothing to listen for: the core answers a frame of a
// connection it does not know with the ended frame.
#define _DEFAULT_SOURCE // glibc and musl declare getentropy only when asked
#include "portals.h"
#include <stdlib.h>
#include <sys/random.h>
#include <unistd.h>

// The numbers Rust reads an event's type and a code by. This line does not compile when the
// header moves one of them.
typedef char numbers[PORTAL_CALL == 1 && PORTAL_REPLY == 2 && PORTAL_OPEN == 3 && PORTAL_CLOSE == 4 && PORTAL_OK == 0 && PORTAL_DENIED == 1 &&
                     PORTAL_UNKNOWN == 2 && PORTAL_FAILED == 3 && PORTAL_GONE == 4 && PORTAL_TIMEOUT == 5 ? 1 : -1];

// A frame leaves on a link. The frame is the core's own buffer: the program copies it before it returns.
typedef void (*portals_sys_send)(void *context, uint32_t link, const uint8_t *frame, size_t length);
// May `who` call `action` of the name `name`. Asked for every call into a name exposed here, `@enter` first.
typedef bool (*portals_sys_allow)(void *context, const uint8_t *name, size_t name_length, uint32_t who, const uint8_t *action,
                                  size_t action_length);
// `who` calls `action` of the name `name` on a connection, with a payload (NULL: none). The program writes its answer
// into `room` when it fits `capacity`: for code 0 the packed value, for another code the message as a packed text, or
// nothing. It says the answer's length in `length` either way, and returns the code.
typedef uint32_t (*portals_sys_act)(void *context, const uint8_t *name, size_t name_length, const uint8_t *action, size_t action_length,
                                    uint32_t who, uint32_t connection, const uint8_t *payload, size_t payload_length, uint8_t *room,
                                    size_t capacity, size_t *length);
// One thing happened: a PORTAL_CALL into a visit of this side, a PORTAL_REPLY, a PORTAL_OPEN or a PORTAL_CLOSE, with its
// event's numbers, the name it is about, the action a call names, and its body (NULL: none). The program copies what it
// is handed before it returns, and answers a call with portals_sys_reply.
typedef void (*portals_sys_told)(void *context, uint32_t type, uint32_t connection, uint32_t index, const uint8_t *name,
                                 size_t name_length, uint32_t who, const uint8_t *action, size_t action_length, uint32_t code,
                                 const uint8_t *body, size_t body_length);

// A name exposed here. The core keeps the name, the description, the type and the actions by pointer, so all of them
// live here: the name in the place, the rest in one room on the heap.
typedef struct {
  char name[37]; // empty: this place is free
  void *kept;    // the actions, then the texts: the actions' names, the description and the type
} place;

// The core and what belongs to it, in one block. The core comes first, so a pointer to it is a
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

// 32 bits from the system's own source. A system that gives none cannot run a core.
static uint32_t random32(void) {
  uint32_t bits;
  if (getentropy(&bits, sizeof bits) != 0) abort();
  return bits;
}

static const portal_api api = { .etherSend = ether_send, .etherListen = portal_unshared, .etherUnlisten = portal_unshared,
                                .allow = allowed, .random = random32, PORTAL_CBOR, PORTAL_OPERATIONS };

// Every action of every name. The core hands it the block as its context, and the program answers it through `act`.
static portal_code run(const portal_event *call, portal_writer *answer, const void *context) {
  const block *b = context;
  size_t length = 0;
  uint32_t code = b->act(getFromState(&b->core, context), call->ref.name.at, call->ref.name.length, call->method.at, call->method.length,
                         call->who, call->ref.connection, call->body.at, call->body.length, answer->bytes, answer->capacity, &length);
  answer->length = length; // past the capacity: it did not fit, and the core answers failed
  return code <= PORTAL_TIMEOUT ? (portal_code)code : PORTAL_FAILED;
}

// ── the core ─────────────────────────────────────────────────────────────────

// NULL: no memory.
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

// The limits this build has: the names a core exposes at once, its connections at once, the largest frame it sends,
// and the bytes of a connection's entries not confirmed yet.
struct portals_sys_limits {
  uint32_t names, connections, frame, queue;
};

struct portals_sys_limits portals_sys_limits(void) {
  return (struct portals_sys_limits){ PORTAL_MAX_EXPOSED, PORTAL_MAX_CONNECTIONS, PORTAL_FRAME_SIZE, PORTAL_QUEUE_SIZE };
}

// ── the hosting side ─────────────────────────────────────────────────────────

// The place of the name `name` exposed here, or NULL.
static place *place_of(block *b, const char *name) {
  for (size_t i = 0; i < PORTAL_MAX_EXPOSED; i++)
    if (b->places[i].name[0] && !strcmp(b->places[i].name, name)) return &b->places[i];
  return NULL;
}

// The bytes a text takes with its end: none for NULL.
static size_t room_for(const char *text) {
  return text ? strlen(text) + 1 : 0;
}

// Copies a text to `*at` and moves `*at` past it. NULL stays NULL.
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

// Exposes actions under a name: the name, what it is in words (NULL: nothing), its type (NULL: none), and the names of
// its actions, each answered through `act`. Every text is copied. False: the name is not an id, it is exposed already,
// every place is taken, or there is no memory.
bool portals_sys_expose(portals_core *core, const char *name, const char *description, const char *type, const char *const *actions,
                        size_t count) {
  block *b = (block *)core;
  place *p = NULL;
  size_t length = strlen(name), size = count * sizeof(portal_action) + room_for(description) + room_for(type);
  for (size_t i = 0; i < count; i++) size += room_for(actions[i]);
  for (size_t i = 0; !p && i < PORTAL_MAX_EXPOSED; i++)
    if (!b->places[i].name[0]) p = &b->places[i];
  // One byte more than the texts take, so the heap is never asked for none: malloc(0) may answer NULL.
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

// Takes a name back. Its visitors get the ended frame, and nobody is told.
void portals_sys_unexpose(portals_core *core, const char *name) {
  place *p = place_of((block *)core, name);
  if (!p) return;
  portal_unexpose(core, p->name);
  forget(p);
}

// ── frames in ────────────────────────────────────────────────────────────────

// The connection a handle names, while it stands, or NULL.
static const portal_connection *held(portals_core *core, uint32_t handle) {
  for (size_t i = 0; handle && i < PORTAL_MAX_CONNECTIONS; i++) {
    const portal_connection *c = &getFromState(core, connections)[i];
    if (getFromState(c, handle) == handle) return c;
  }
  return NULL;
}

// Hands one event to the program. A call into a name exposed with no actions is answered unknown at once: a name exposed
// here answers through its actions alone. A call comes on a connection that stands.
static void tell(const portal_event *event, portals_core *core) {
  if (event->type == PORTAL_CALL && getFromState(held(core, event->ref.connection), hosted)) {
    portal_fail(core, &event->ref, PORTAL_UNKNOWN, NULL);
    return;
  }
  ((block *)core)->told(getFromState(core, context), event->type, event->ref.connection, event->ref.index, event->ref.name.at,
                        event->ref.name.length, event->who, event->method.at, event->method.length, event->code, event->body.at,
                        event->body.length);
}

// A whole frame arrived on a link, from who the medium vouches for.
void portals_sys_arrive(portals_core *core, uint32_t link, uint32_t who, const uint8_t *frame, size_t length) {
  portal_arrival arrival = portal_arrive(link, who, frame, length);
  portal_event event;
  while (portal_next(core, &arrival, &event)) tell(&event, core);
}

// A link is over: every connection on it ends with gone and the message `why` (NULL: none), and nothing is sent for it.
void portals_sys_link_ended(portals_core *core, uint32_t link, const char *why) {
  portal_link_ended(core, link, why, tell);
}

void portals_sys_flush(portals_core *core) {
  portal_flush(core);
}

void portals_sys_tick(portals_core *core) {
  portal_tick(core);
}

// ── the visiting side ────────────────────────────────────────────────────────

// Enters what another core exposes under `name`, over a link. The name is kept in a room that no connection of the
// core points at. 0: the name is not an id, or no place is free.
uint32_t portals_sys_enter(portals_core *core, const char *name, uint32_t link) {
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
    return portal_enter(core, room, link);
  }
  return 0;
}

// Queues a call of `action`, with a packed payload (NULL: none). Returns its index, which the reply will carry.
// 0: it could not be queued, or the connection is over.
uint32_t portals_sys_call(portals_core *core, uint32_t connection, const char *action, const uint8_t *payload, size_t payload_length) {
  return portal_call(core, connection, action, (portal_bytes){ payload, payload_length });
}

// Answers a call of the host into a visit of this side, written as `act` writes an answer: for code 0 the packed value,
// for another code the message as a packed text, or no bytes for none. True: the core took it, or the connection is
// over. False: it found no room while entries of this side wait to be confirmed, and the connection stands: nothing
// was said, and the program says it again.
bool portals_sys_reply(portals_core *core, uint32_t connection, uint32_t index, uint32_t code, const uint8_t *answer, size_t length) {
  portal_ref ref = { connection, index, PORTAL_NONE };
  portal_reader message = portal_reader_of((portal_bytes){ answer, length });
  portal_bytes body = code ? portal_read_bytes(&message, PORTAL_TEXT) : (portal_bytes){ answer, length };
  portal_code ends = code <= PORTAL_TIMEOUT ? (portal_code)code : PORTAL_FAILED;
  return getFromState(core, api)->reply(&ref, ends, body.length ? body : PORTAL_NONE, core) || !held(core, connection);
}

// Ends a connection from this side: the ended frame with gone. Nobody is told.
void portals_sys_leave(portals_core *core, uint32_t connection) {
  portal_leave(core, connection);
}
