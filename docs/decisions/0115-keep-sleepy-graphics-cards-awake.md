---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0115: On Windows the app keeps a graphics card awake that wakes up slowly

## Context

The window stood still for half a second now and then, mostly at the first click or key after a short pause. The app's own work took a few milliseconds, the rest was waiting for the graphics card: of 443 slow frames on one computer 368 took 450 to 550 ms.

The driver puts the card to sleep between two pictures and sometimes needs up to half a second to wake it. Every program that gives it work waits, whichever call it uses. A small program without any of our code shows the same. Measured on a Radeon 860M with driver 32.0.31044.1004, one picture after a pause of one to two seconds:

| The card gets a little work | Slow pictures |
|---|---|
| never | 24 of 204, 21 of 204 |
| every 400 ms | 11 of 173 |
| every 200 ms | 1 of 174 |
| every 100 ms | 0 of 174 |
| every 50 ms | 0 of 174 |

The same program beside the app with this change: 0 of 209 slow while the app was used, 18 of 205 while nobody used it.

## Decision

`app_base::graphics_wake` watches how long pictures take to show. One that took 300 ms or more right after a pause marks a card that sleeps: on the measured computer nearly every slow one took 300 to 700 ms, and almost none 150 to 300. From then on a thread clears a texture of one pixel every 100 ms, on a device of its own, until 10 seconds after the last input in the app.

## Alternatives

- `DXGI_PRESENT_DO_NOT_WAIT`: the stall stays, the wait only moves to another call.
- Draw the window all the time: costs far more, and the drawing would hang in the same place.
- Always on, on every computer: costs battery where nothing is wrong.
- A setting: nobody would find it, and the app can tell by itself.

## Consequences

- The first stall after each start stays, and one can come with the first input after a longer pause.
- Computers with a card that wakes up fast never start the thread.
- A card that is slow all the time does not count: only pictures after a pause do.
- When a driver no longer does this, nothing has to be removed: the thread does not start.
