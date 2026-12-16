---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0043: Status integrations behind one interface

## Context

Users want their Teams presence, camera, microphone, call, meeting, hand and share state
in Home Assistant and other home-automation tools, and they want to switch the camera,
microphone and their hand from there. MQTT is the first transport, but REST, Kafka or a
plain socket are plausible later. Publishing must not block the interface when the broker
is slow or unreachable, and the app must keep behaving like Teams: the integration only
reads local state and never sends anything to Teams on its own.

## Decision

Add `crates/integrations` with `status::StatusPublisher`, a `Send + Sync` trait whose
`publish(&StatusSnapshot)` is non-blocking. `status::StatusSnapshot` carries the reduced
values (`UserPresence`, `CameraStatus`, `MicrophoneStatus`, `in_call`, `meeting`,
`hand_raised`, `sharing`, `incoming_call`) that every transport shares; `in_call` is true
for any live call, `meeting` only for a live meeting, and `incoming_call` for a ring that
has not been answered. A transport also hands back the switches it received: the
application polls `take_commands()` and applies `StatusCommand::SetCamera`,
`SetMicrophone` and `SetHand` through the same call actions as the buttons, so a
transport never calls into the interface thread.

The presence sensor has five values. `invisible` is the user who chose "Offline" in Teams
while the app runs; `offline` is no session at all, which is also what a closed app leaves
behind. MQTT implements the trait in `integrations::mqtt`; a future transport implements
it beside MQTT and the application does not change.

`app-state` owns the saved settings and a one second tick that drains the commands, turns
the current presence and call into a snapshot and hands it to the publisher. The MQTT
connection lives on the network runtime and receives snapshots through a `watch` channel,
so equal snapshots send nothing.

The connection settings (host, port, TLS, credentials, topic prefix, Home Assistant
discovery) are stored as JSON in the local database under `mqtt.settings`, like the MCP
settings. The password is stored there in plain text and masked in the page; it is never
logged. One retained document holds every value:

- `{prefix}/{node}/state` — JSON
  `{presence, camera, microphone, in_call, meeting, hand_raised, sharing, incoming_call}`.
- `{prefix}/{node}/camera/set` — `ON` or `OFF` from the Home Assistant camera switch.
- `{prefix}/{node}/microphone/set` — `ON` or `OFF` from the microphone switch.
- `{prefix}/{node}/raise_hand/set` — `ON` or `OFF` from the raise-hand switch.

The node derives from the account, so two accounts on one broker do not overwrite each
other. Discovery documents go under
`homeassistant/{sensor|switch|binary_sensor}/{node}/{object}/config`, retained, and every
entity reads the one state document through a `value_template`. Discovery is on by
default; turning it off removes the entities.

The last will carries the whole off document (`presence: offline`, everything else off),
retained, so a crash changes every sensor at once instead of leaving some stale. A closed
app keeps its device in Home Assistant with every value off: dropping the publisher
publishes the same document before the clean disconnect, and the will covers the cases
where the process dies without publishing.

## Consequences

Home Assistant users get the entities without configuration beyond enabling discovery: a
presence sensor, in-call, meeting, incoming-call and screen-sharing binary sensors, and
camera, microphone and raise-hand switches. Other transports can reuse the same snapshot
and settings page later. Two devices signed into the same account share a node id on one
broker, so only one of them should publish at a time; a device part in the topic would be
the fix if that becomes common. Turning the server off sends the off document; turning
discovery off removes the entities instead of leaving them behind.
