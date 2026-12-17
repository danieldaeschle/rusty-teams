---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0046: Outgoing status integrations behind one interface

## Context

Users want their Teams presence, camera, microphone, call, meeting, hand and share state
in Home Assistant and other home-automation tools, and they want to switch the camera,
microphone and their hand from there. MQTT is the first transport, but REST, Kafka or a
plain socket are plausible later. Publishing must not block the interface when the broker
is slow or unreachable, and the app must keep behaving like Teams: the integration only
reads local state and sends to Teams only when a switch asked for it.

## Decision

Add `crates/integrations` with `status::StatusPublisher`, a `Send + Sync` trait whose
`publish(&StatusSnapshot)` is non-blocking. `status::StatusSnapshot` carries the reduced
values (`UserPresence`, `CameraStatus`, `MicrophoneStatus`, `in_call`, `meeting`,
`hand_raised`, `sharing`, `incoming_call`) that every transport shares; `in_call` is true
for any live call, `meeting` only for a live meeting, and `incoming_call` for a ring that
has not been answered. A transport also hands back the switches it received: the
application polls `take_commands()` and applies `StatusCommand::SetCamera`,
`SetMicrophone` and `SetHand` through the same call actions as the buttons, so a
transport never calls into the interface thread. The camera and microphone actions keep
the request that is in flight apart from the confirmed state: two switches for the same
value in one tick send one command, and a start the call loop refuses leaves the
confirmed state off, so a retried `ON` is sent again instead of reporting a camera or
microphone that never opened.

The presence sensor has five values. `invisible` is the user who chose "Offline" in Teams
while the app runs; `offline` is no session at all, which is also what a closed app leaves
behind. While the app is still signing in, or the directory has not loaded the own
presence yet, nothing is published: the first second of a launch must not claim that the
app is closed. When sign-in ends without a session, the cached kind is not a session any
more, so the sensor says `offline` instead of the last `connected`.

`app-state` owns the live bridge and the one second tick that drains the commands, turns
the current presence and call into a snapshot and hands it to the publisher;
`integrations` owns the settings type and the transport. The MQTT connection lives on the
network runtime and receives snapshots through a `watch` channel, so equal snapshots send
nothing. The tick runs only while a publisher exists.

The connection settings (host, port, TLS, credentials, topic prefix, Home Assistant
discovery) are stored as JSON in the local database under `mqtt.settings`, like the MCP
settings. A random install id is created once and kept with them: it separates two
installations on one broker and is the MQTT client id, so two people never take each
other's session or merge their Home Assistant devices. The password follows the keyring
rule for CalDAV credentials (ADR 0019): it lives in the OS keyring under
`rusty-teams.mqtt`, keyed by the install id, and the settings document keeps it only as
the fallback when the keyring is unavailable (no Secret Service, a failed unlock, a failed
write). A document from before that rule is moved into the keyring on the next launch,
and the keyring is read only when a server is configured. When a keyring write fails, a
marker records that the document owns the latest choice, including a cleared password, so
an older keyring entry can never bring back a password the user replaced or deleted. The
document receives the new password before the marker names it owner, and the marker moves
back to the keyring only after the keyring write succeeded and that marker was recorded.
An exit between two of those writes leaves either the old entry in force or the document's
value to be retried into the keyring, never an empty document that a launch would read as
an explicit clear and act on by deleting what is saved. The document copy is kept until
the keyring marker is recorded, and the move is retried on the next save. A keyring that
cannot be read leaves the password unknown rather than empty: an unrelated settings save
keeps the entry, and only an explicit edit touches it. A launch that skipped the read
because no server was configured reads the entry when a host is added, for that submitted
server, and the marker decides what wins: the document's value is retried into the keyring
instead of being replaced by an older entry, and a document fallback is never dropped
before the keyring has it. A settings write that fails is reported on the page instead of
showing the change as recorded. The page masks the password, it is never written to a log,
and `MqttSettings` masks it in `Debug`, so `{:?}` on the whole document cannot leak it.

One retained document holds every value:

- `{prefix}/{node}/state` — JSON
  `{presence, camera, microphone, in_call, meeting, hand_raised, sharing, incoming_call}`.
- `{prefix}/{node}/camera/set` — `ON` or `OFF` from the Home Assistant camera switch.
- `{prefix}/{node}/microphone/set` — `ON` or `OFF` from the microphone switch.
- `{prefix}/{node}/raise_hand/set` — `ON` or `OFF` from the raise-hand switch.

A `/set` payload is an event, not state. A retained `ON` would come back on every
subscribe after a reconnect and could switch the camera on again after the user turned it
off, so payloads with the retain flag set are ignored; only the state document and the
discovery documents are retained.

The node is `rusty_teams` plus the install id, plus the account when the app knows one,
so two accounts on one broker do not overwrite each other. A prefix with `+`, `#` or a
NUL would break the protocol, so it is rejected in the page and the default is used for
topics if one was stored before; a pasted `mqtt://broker/path` loses its scheme, path and
port in the host field, because the port has its own field. A pasted `mqtts://` or
`ssl://` host turns TLS on, so a secure scheme can never end up on a plaintext
connection with the credentials in the clear; plaintext stays possible when the user
chooses it explicitly. Discovery documents go under
`homeassistant/{sensor|switch|binary_sensor}/{node}/{object}/config`, retained, and every
entity reads the one state document through a `value_template`. A broker that accepts the
connection and the state topic but refuses a `/set` subscription is reported on the
settings page, naming the switch it affects: the switch would never deliver a command,
while the state keeps being published. Discovery is on by default; turning it off removes
the entities. Home Assistant
entity names and the manufacturer stay English like the rest of the discovery document;
they are not part of the app catalogs.

The last will carries the whole off document (`presence: offline`, everything else off),
retained, so a crash changes every sensor at once instead of leaving some stale. A closed
app keeps its device in Home Assistant with every value off: dropping the publisher
publishes the same document before the clean disconnect, and the will covers the cases
where the process dies without publishing. The current snapshot, when one exists, is
published again after the connection is up, for a few seconds, because a will from a
superseded session can land just after it. A clean disconnect is only sent when the off
document was accepted, so a full request queue lets the will fire instead of leaving a
live retained state. Cleanup confirms that the off document entered the local request
queue, not that the broker acknowledged it; a clean DISCONNECT discards the will, so an
off document the broker never acknowledges is covered by the next connection, not by the
will. Quitting drops the publisher and then waits for the final publish within the
cleanup deadline before the process leaves; the will remains the fallback when the
connection drops or the cleanup deadline passes before the disconnect is sent. No state is
published before the bridge has submitted a snapshot, so a launch does not show `offline`
while the presence is still loading.

When the broker is unreachable the app retries with a 2 to 60 second backoff. Presence or
call changes keep the latest snapshot in the watch channel for the next connection instead
of shortening the wait, so a busy call during an outage does not turn the backoff into a
reconnect loop.

## Consequences

Home Assistant users get the entities without configuration beyond enabling discovery: a
presence sensor, in-call, meeting, incoming-call and screen-sharing binary sensors, and
camera, microphone and raise-hand switches. Other transports can reuse the same snapshot
and settings page later. Anyone who can publish to the broker can switch the camera,
microphone and hand, which the page says next to the topics; a broker that needs
credentials is the way to keep that closed. The TLS setup trusts the system store only,
so a self-signed home broker is not supported yet. Turning the server off sends the off
document; turning discovery off removes the entities on the next connection instead of
leaving them behind, because removing them needs a broker connection and publishing
being off leaves none.

The publisher belongs to the account's home organization, and the settings page of a
guest organization edits that same publisher. A call that a guest organization holds is
therefore not reported, and the switches act on the home organization's call; following
the guest call would need one bridge reading every organization's call holder, which is
left for a follow-up. Account presence, the settings and the password are shared, so the
usual case of one signed-in organization is unaffected.
