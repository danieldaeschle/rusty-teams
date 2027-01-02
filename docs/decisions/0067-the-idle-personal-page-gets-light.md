---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0067: The idle page of a personal account gets light

## Context

ADR 0022 and 0042 park the idle Teams tab of a work account and leave personal accounts out. There the tab is in use all the time: every request runs in it, and so does the message socket. On one account the hidden browser held 815 MB, of which the Teams web app was about 580 MB. The same tab on `robots.txt` of the same origin left about 300 MB, and the app's own scripts and sockets went on working there, since they need only the origin, its storage and a token. The options were to keep the web app loaded, to sign in without a browser (against ADR 0003), or to park with more care.

## Decision

With a Chromium browser on Linux and macOS, and since 2026-12-31 in the page inside the app (WebView2 on Windows, WebKit on macOS), the tab of a personal account moves to the park page a minute after it was opened or last held, under these rules. The sync keeps using the page all along.

- What asks the page regularly keeps its connection. Each new one counts as a use, and the activity, read every 30 seconds over a new one, kept the tab from ever parking.
- A request in the page and a navigation exclude each other. Requests also wait until the returning web app has stopped redirecting itself, for 10 seconds at most. A request keeps the page until it has answered, so each one has a time limit. If the connection is lost during a write, the page stays for that time. A request that only reads gives the page back as soon as nobody waits for it, and one that writes 45 seconds after its limit even without an answer, so a stuck one does not hold up the renewal of the sign-in for long. A call holds the tab from the first ring to its end, since its callbacks arrive through the page. A ring during a navigation stops it, unless the new page is already there. On Windows the web app is already gone once the page of no site is there (see Consequences). If the network fails or a call rings in the moment until the park page has loaded, the next checks repair the page, after the call if there is one.
- It parks only with its sockets connected (messages and calls), a network, a refresh token and at least 20 minutes left on the tokens. On the park page they must be back within 40 seconds, or the web app is loaded again. After three failures in a row it stays loaded until the next start. A return to the web app that did not load is tried again, and a tab that this never moved is left alone.
- Only the web app renews the sign-in. It is loaded again four minutes before a token ends, since it does not renew one that is still good, and the tab parks once there is a new one.
- The token for names, pictures and the own status is renewed only when the web app needs it, which a hidden page may never do. Five minutes after the return without it, the sign-in alone is enough.
- `RUSTY_TEAMS_FULL_PAGE=1` keeps the web app loaded, and loads it again in a tab found on the park page.

## Consequences

- The park page stays in the web app's renderer process. A garbage collection after the checks took that process from about 300 to 85 MB, and the whole browser from 535 to 314 MB. On Windows that left about 230 MB in the process, most of it not on the heap of the page. There the service worker of the web app outlives its page by half a minute and keeps the old process, and a page of the same site gets that process again. So the tab goes to a page of no site first, the service worker is stopped, and two seconds later that page goes on to the park page by itself, which then gets a new process: 48 MB for the page, 145 MB for the whole WebView2. A parked work account has 120 MB.
- The web app loads about once per token lifetime (about 8 hours), besides the start.
- The sockets reconnect at each change, which takes some seconds. Messages of that time come with the next sync.
- During a call the light page is neither checked nor left. If its sockets are down, or a token ends, that is repaired only after the call. Moving the page would cut the call for sure.
- Microsoft can change what the park page allows. The checks then fail and the app runs as before, with the web app loaded.
- The page inside the app used to go to the park page after a minute without any of these rules, as for a work account. The rules replace that, and its web view of a personal account does not close when it is idle, since the sockets live in it.
- On WebKit nothing collects the garbage of the old page on request, so less memory may come back there. Neither web view was tried with a personal account before this was merged.
- Firefox browsers still keep the web app loaded, as for work accounts.
