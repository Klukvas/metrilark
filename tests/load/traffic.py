#!/usr/bin/env python3
"""Synthetic traffic shape for the 5-02 k6 profiles, deterministic by seed.

    python3 -I tests/load/traffic.py --seed 502 --out shape.json

The shape is what k6 cycles through: which site (organization/project) a
visit lands on, its pages, session length, referrer, UTM tags, User-Agent and
the synthetic client address prefix, and the order in which k6 sends the
visits' events (`order`): interleaved as independent visitors would arrive. Nothing in it is personal: hosts are
under the reserved `.example` TLD (RFC 2606), client prefixes come from the
benchmark range 198.18.0.0/15 (RFC 2544), and User-Agent strings are generic
browser builds. The same seed always gives byte-identical output.

Site weights are bounded so that no project and no organization can reach
its admission limit at the highest profile rate (ADR-0004 п. 5: a paid project
100 EPS, an organization 200 EPS): the load must meet the global ceiling of
600 EPS first, not a tenant limit.
"""
from __future__ import annotations

import argparse
import json
import random
import sys
from dataclasses import asdict, dataclass
from pathlib import Path

SCHEMA = "metrilark.load.shape.v2"
# ADR-0004 п. 5 (paid plan): project 100 EPS, organization 200 EPS.
PROJECT_LIMIT_EPS = 100.0
ORGANIZATION_LIMIT_EPS = 200.0
# Headroom below each limit: shares are sized for 80 % of it at the top rate.
LIMIT_HEADROOM = 0.8
# The top event rate of profiles.json (above_ceiling).
DEFAULT_TOP_RATE_EPS = 800.0
DEFAULT_SITES = 18
DEFAULT_ORGANIZATIONS = 6
DEFAULT_VISITS = 5000
# Paths per site; a Zipf-like choice gives a few popular pages and a long tail.
PATHS_PER_SITE = 40
PATH_EXPONENT = 1.1
# Session length: geometric, mean ≈ 1 / SESSION_STOP pages, cut at MAX_PAGES.
SESSION_STOP = 0.35
MAX_PAGES = 12
# Share of visits with a referrer and with UTM tags.
REFERRER_SHARE = 0.45
UTM_SHARE = 0.15
# Share of non-pageview events (one custom event after a page).
CUSTOM_EVENT_SHARE = 0.1
# /24 prefixes of 198.18.0.0/15: 512 in total; the last four (508-511) are the
# abuse scenario's (tests/load/k6/ingest.js ABUSE_PREFIXES).
BENCHMARK_PREFIXES = 508
REFERRER_HOSTS = ("search.example", "news.example", "social.example", "mail.example", "forum.example")
UTM_SOURCES = ("newsletter", "partner", "ads")
UTM_MEDIUMS = ("email", "cpc", "referral")
CUSTOM_EVENTS = (("signup_click", {"plan": "pro"}), ("download", {"format": "pdf"}),
                 ("video_play", {"position": 1}))
# The send order. Each visit starts at a uniform point of the cycle and each next event of it
# follows after an exponential gap of mean ORDER_GAP_SHARE of the cycle: ≈ 300 events, ≈ 0.6 s
# at 500 EPS. Sending a visit's events back to back put runs of 27 of 30 and 43 of 60 consecutive
# requests on one organization (steady_500, 2026-12-22); real pageviews of one visitor are seconds
# apart, with other visitors' requests between them.
ORDER_GAP_SHARE = 0.02
# Its own stream of the seed, so the visits stay those of v1 for the same seed.
ORDER_SEED_SALT = 0x5EED
# The clustering statistic of shape.json: windows of consecutive requests, and the in-flight bodies
# one organization may hold per ingest replica (crates/ingestion/src/http/body_budget.rs:11,
# 64 MiB / 5 / 512 KiB).
ORDER_WINDOWS = (30, 60, 130)
ORGANIZATION_BODIES = 25
USER_AGENTS = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0",
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
    "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
)


@dataclass(frozen=True)
class Site:
    index: int
    organization: int
    domain: str
    weight: float


@dataclass(frozen=True)
class Visit:
    site: int
    prefix: int
    user_agent: int
    pages: tuple[str, ...]
    referrer: str | None
    utm: dict[str, str] | None
    custom: tuple[str, dict[str, object]] | None


def site_domain(index: int) -> str:
    return f"site-{index:02d}.load.example"


def max_shares(top_rate_eps: float, organizations: int, sites: int) -> tuple[float, float]:
    """The largest site and organization shares that keep both limits out of reach."""
    if top_rate_eps <= 0:
        raise ValueError("top rate must be positive")
    site_share = LIMIT_HEADROOM * PROJECT_LIMIT_EPS / top_rate_eps
    organization_share = LIMIT_HEADROOM * ORGANIZATION_LIMIT_EPS / top_rate_eps
    if site_share * sites < 1 or organization_share * organizations < 1:
        raise ValueError(f"{sites} sites in {organizations} organizations cannot carry {top_rate_eps} EPS "
                         "below the project and organization limits")
    return site_share, organization_share


def bounded_weights(raw: list[float], cap: float) -> list[float]:
    """Normalize, then clip every weight at `cap` and spread the excess over the rest."""
    total = sum(raw)
    weights = [value / total for value in raw]
    for _ in range(len(weights)):
        excess = sum(max(0.0, value - cap) for value in weights)
        if excess <= 1e-12:
            break
        free = [index for index, value in enumerate(weights) if value < cap]
        room = sum(cap - weights[index] for index in free)
        if room <= 0:
            raise ValueError("weights cannot be bounded")
        weights = [min(value, cap) for value in weights]
        weights = [value + excess * (cap - value) / room if index in free else value
                   for index, value in enumerate(weights)]
    return weights


def snake_owners(weights: list[float], organizations: int) -> list[int]:
    """Deal sites to organizations by descending weight, 0..n-1 then n-1..0, to balance their shares."""
    ranked = sorted(range(len(weights)), key=lambda index: (-weights[index], index))
    owners = [0] * len(weights)
    for position, index in enumerate(ranked):
        lap, offset = divmod(position, organizations)
        owners[index] = offset if lap % 2 == 0 else organizations - 1 - offset
    return owners


def site_weights(sites: int, organizations: int, top_rate_eps: float) -> list[float]:
    """Site popularity by index (site 0 the busiest), independent of the seed so
    that `run.py setup` assigns sites to organizations exactly as every shape does."""
    site_cap, _ = max_shares(top_rate_eps, organizations, sites)
    return bounded_weights([1.0 / (rank + 1) ** 0.5 for rank in range(sites)], site_cap)


def make_sites(sites: int, organizations: int, top_rate_eps: float) -> list[Site]:
    _, organization_cap = max_shares(top_rate_eps, organizations, sites)
    weights = site_weights(sites, organizations, top_rate_eps)
    owners = snake_owners(weights, organizations)
    for organization in range(organizations):
        share = sum(weight for weight, owner in zip(weights, owners) if owner == organization)
        if share > organization_cap + 1e-9:
            raise ValueError(f"organization {organization} share {share:.3f} exceeds {organization_cap:.3f}")
    return [Site(index, owners[index], site_domain(index), round(weights[index], 9)) for index in range(sites)]


def session_length(rng: random.Random) -> int:
    pages = 1
    while pages < MAX_PAGES and rng.random() > SESSION_STOP:
        pages += 1
    return pages


def path_catalog() -> tuple[str, ...]:
    fixed = ("/", "/pricing", "/about", "/contact", "/docs", "/blog")
    generated = tuple(f"/blog/post-{n}" if n % 2 else f"/docs/page-{n}" for n in range(PATHS_PER_SITE - len(fixed)))
    return fixed + generated


def choose_path(rng: random.Random, catalog: tuple[str, ...]) -> str:
    weights = [1.0 / (rank + 1) ** PATH_EXPONENT for rank in range(len(catalog))]
    return rng.choices(catalog, weights=weights, k=1)[0]


def make_visit(rng: random.Random, sites: list[Site], catalog: tuple[str, ...]) -> Visit:
    site = rng.choices(sites, weights=[item.weight for item in sites], k=1)[0]
    pages = tuple(choose_path(rng, catalog) for _ in range(session_length(rng)))
    referrer = f"https://{rng.choice(REFERRER_HOSTS)}/" if rng.random() < REFERRER_SHARE else None
    utm = ({"utm_source": rng.choice(UTM_SOURCES), "utm_medium": rng.choice(UTM_MEDIUMS),
            "utm_campaign": f"campaign-{rng.randrange(5)}"} if rng.random() < UTM_SHARE else None)
    custom = CUSTOM_EVENTS[rng.randrange(len(CUSTOM_EVENTS))] if rng.random() < CUSTOM_EVENT_SHARE else None
    return Visit(site.index, rng.randrange(BENCHMARK_PREFIXES), rng.randrange(len(USER_AGENTS)),
                 pages, referrer, utm, custom)


def visit_events(visit: dict[str, object]) -> int:
    """A visit's requests: one per page, then its custom event (k6/lib.js flatten)."""
    return len(visit["pages"]) + (1 if visit["custom"] else 0)


def event_order(visits: list[dict[str, object]], order_seed: int) -> list[list[int]]:
    """[visit, step] pairs in send order; within a visit the steps keep their order."""
    rng = random.Random(order_seed)
    keyed = []
    for number, visit in enumerate(visits):
        at = rng.random()
        for step in range(visit_events(visit)):
            keyed.append((at, number, step))
            at += rng.expovariate(1 / ORDER_GAP_SHARE)
    return [[number, step] for _, number, step in sorted(keyed)]


def clustering(organizations: list[int], window: int) -> dict[str, float]:
    """The most requests of one organization in `window` consecutive requests of the repeating cycle,
    and the share of such windows where it exceeds ORGANIZATION_BODIES."""
    cycle = organizations + organizations[:window - 1]
    counts: dict[int, int] = {}
    worst, over = 0, 0
    for index, organization in enumerate(cycle):
        counts[organization] = counts.get(organization, 0) + 1
        if index >= window:
            counts[cycle[index - window]] -= 1
        if index >= window - 1:
            top = max(counts.values())
            worst, over = max(worst, top), over + (top > ORGANIZATION_BODIES)
    return {"max_same_organization": worst, "share_over_organization_bodies": round(over / len(organizations), 6)}


def order_clustering(order: list[list[int]], visits: list[dict[str, object]],
                     sites: list[dict[str, object]]) -> dict[str, dict[str, float]]:
    owner = {site["index"]: site["organization"] for site in sites}
    organizations = [owner[visits[number]["site"]] for number, _ in order]
    return {str(window): clustering(organizations, window) for window in ORDER_WINDOWS if window <= len(organizations)}


def order_facts(path: Path) -> dict[str, object]:
    """What facts.json records of a run's send order."""
    shape = json.loads(path.read_text(encoding="utf-8"))
    return {key: shape[key] for key in ("order_seed", "order_gap_share", "order_clustering")}


def generate(seed: int, sites: int, organizations: int, visits: int, top_rate_eps: float) -> dict[str, object]:
    if not 1 <= organizations <= sites:
        raise ValueError("need 1 ≤ organizations ≤ sites")
    if visits < 1:
        raise ValueError("need at least one visit")
    rng = random.Random(seed)
    site_list = make_sites(sites, organizations, top_rate_eps)
    catalog = path_catalog()
    visit_list = [asdict(make_visit(rng, site_list, catalog)) for _ in range(visits)]
    site_dicts = [asdict(site) for site in site_list]
    order_seed = seed ^ ORDER_SEED_SALT
    order = event_order(visit_list, order_seed)
    return {
        "schema": SCHEMA,
        "seed": seed,
        "top_rate_eps": top_rate_eps,
        "organizations": organizations,
        "sites": site_dicts,
        "user_agents": list(USER_AGENTS),
        "prefix_count": BENCHMARK_PREFIXES,
        "visits": visit_list,
        "order_seed": order_seed,
        "order_gap_share": ORDER_GAP_SHARE,
        "order": order,
        "order_clustering": order_clustering(order, visit_list, site_dicts),
    }


def render(shape: dict[str, object]) -> str:
    return json.dumps(shape, sort_keys=True, separators=(",", ":"), ensure_ascii=False) + "\n"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--sites", type=int, default=DEFAULT_SITES)
    parser.add_argument("--organizations", type=int, default=DEFAULT_ORGANIZATIONS)
    parser.add_argument("--visits", type=int, default=DEFAULT_VISITS)
    parser.add_argument("--top-rate", type=float, default=DEFAULT_TOP_RATE_EPS, help="highest profile rate, EPS")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        shape = generate(args.seed, args.sites, args.organizations, args.visits, args.top_rate)
        with open(args.out, "x", encoding="utf-8") as sink:
            sink.write(render(shape))
    except (OSError, ValueError) as error:
        print(f"traffic: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
