"""The restore drill's wait for the stand's Caddy to route to a restarted ingest.

While ingest is stopped Caddy's active health check marks the upstream down; it marks it up again only at its
next tick, and the local /readyz of the new process says nothing about that. A request in the gap gets Caddy's
503 "no ready upstream" after the try window. The drill waits for the proxy before it sends measured events;
the measured sends themselves are never retried (a 503 after this wait is a product signal)."""
from __future__ import annotations

import http.client
import time
from collections.abc import Callable

# config/caddy/Caddyfile, ingest upstream: `health_interval 5s` (the next health tick re-marks the upstream up)
# and `lb_try_duration 3s` (a request that arrives before the tick waits this long, then answers 503).
CADDY_HEALTH_INTERVAL_SECONDS = 5
CADDY_TRY_DURATION_SECONDS = 3
# One full tick plus one try window is 8 s; the margin covers a slow health probe (`health_timeout 3s`) and
# a loaded CI host. A proxy that still answers 5xx after this never recovers: that is a defect, not a race.
PROXY_ROUTE_SECONDS = 20
PROXY_POLL_SECONDS = 1


def wait_for_proxy_route(probe: Callable[[], int], *, timeout: float = PROXY_ROUTE_SECONDS,
                         poll: float = PROXY_POLL_SECONDS, clock: Callable[[], float] = time.monotonic,
                         sleep: Callable[[float], None] = time.sleep) -> float:
    """Poll `probe` (an HTTP status through Caddy) until it is not a 5xx; return the seconds waited.
    A refused or timed-out connection, or a malformed answer (http.client.HTTPException, e.g. a connection
    closed before the status line), counts as "not yet". At the deadline: RuntimeError naming Caddy."""
    started = clock()
    last = "no answer"
    while True:
        try:
            status = probe()
        except (OSError, http.client.HTTPException) as error:
            last = f"{type(error).__name__}: {error}"
        else:
            if status < 500:
                return clock() - started
            last = f"HTTP {status}"
        if clock() - started >= timeout:
            raise RuntimeError(
                f"Caddy did not re-mark the restarted ingest healthy within {timeout:g} s (health_interval "
                f"{CADDY_HEALTH_INTERVAL_SECONDS} s + lb_try_duration {CADDY_TRY_DURATION_SECONDS} s); "
                f"last answer: {last}")
        sleep(poll)
