"""Offline tests of tests/load/traffic.py: determinism by seed and distribution bounds."""
from __future__ import annotations

import importlib.util
import statistics
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


traffic = load("metrilark_load_traffic", HERE / "traffic.py")
TOP = traffic.DEFAULT_TOP_RATE_EPS


def shape(seed: int = 502, visits: int = 4000) -> dict:
    return traffic.generate(seed, traffic.DEFAULT_SITES, traffic.DEFAULT_ORGANIZATIONS, visits, TOP)


class Determinism(unittest.TestCase):
    def test_same_seed_gives_byte_identical_output(self) -> None:
        self.assertEqual(traffic.render(shape(7)), traffic.render(shape(7)))

    def test_another_seed_gives_another_shape(self) -> None:
        self.assertNotEqual(traffic.render(shape(7)), traffic.render(shape(8)))


class Bounds(unittest.TestCase):
    def setUp(self) -> None:
        self.shape = shape()
        self.site_cap, self.org_cap = traffic.max_shares(TOP, traffic.DEFAULT_ORGANIZATIONS, traffic.DEFAULT_SITES)

    def test_site_weights_sum_to_one_and_stay_under_the_project_limit(self) -> None:
        weights = [site["weight"] for site in self.shape["sites"]]
        self.assertAlmostEqual(sum(weights), 1.0, places=6)
        self.assertLessEqual(max(weights) * TOP, traffic.PROJECT_LIMIT_EPS)
        self.assertLessEqual(max(weights), self.site_cap + 1e-9)

    def test_organization_shares_stay_under_the_organization_limit(self) -> None:
        shares: dict[int, float] = {}
        for site in self.shape["sites"]:
            shares[site["organization"]] = shares.get(site["organization"], 0.0) + site["weight"]
        self.assertEqual(len(shares), traffic.DEFAULT_ORGANIZATIONS)
        self.assertLessEqual(max(shares.values()), self.org_cap + 1e-9)

    def test_session_lengths_are_bounded_with_a_plausible_mean(self) -> None:
        lengths = [len(visit["pages"]) for visit in self.shape["visits"]]
        self.assertGreaterEqual(min(lengths), 1)
        self.assertLessEqual(max(lengths), traffic.MAX_PAGES)
        self.assertTrue(2.2 <= statistics.mean(lengths) <= 3.4, statistics.mean(lengths))

    def test_paths_are_skewed_towards_the_head_of_the_catalog(self) -> None:
        pages = [page for visit in self.shape["visits"] for page in visit["pages"]]
        self.assertGreater(pages.count("/") / len(pages), 0.1)
        self.assertLessEqual(len(set(pages)), traffic.PATHS_PER_SITE)

    def test_shares_of_referrer_utm_and_custom_events_are_near_their_targets(self) -> None:
        visits = self.shape["visits"]
        for key, target in (("referrer", traffic.REFERRER_SHARE), ("utm", traffic.UTM_SHARE),
                            ("custom", traffic.CUSTOM_EVENT_SHARE)):
            share = sum(1 for visit in visits if visit[key]) / len(visits)
            self.assertAlmostEqual(share, target, delta=0.04, msg=key)

    def test_only_synthetic_hosts_and_benchmark_prefixes(self) -> None:
        for site in self.shape["sites"]:
            self.assertTrue(site["domain"].endswith(".load.example"))
        for visit in self.shape["visits"]:
            self.assertTrue(0 <= visit["prefix"] < traffic.BENCHMARK_PREFIXES)
            if visit["referrer"]:
                self.assertRegex(visit["referrer"], r"^https://[a-z]+\.example/$")


class SendOrder(unittest.TestCase):
    def setUp(self) -> None:
        self.shape = shape(visits=traffic.DEFAULT_VISITS)
        self.owner = {site["index"]: site["organization"] for site in self.shape["sites"]}

    def visit_order(self) -> list[list[int]]:
        return [[number, step] for number, visit in enumerate(self.shape["visits"])
                for step in range(traffic.visit_events(visit))]

    def test_every_event_once_and_each_visit_in_its_own_order(self) -> None:
        order = self.shape["order"]
        self.assertEqual(sorted(order), self.visit_order())
        last: dict[int, int] = {}
        for number, step in order:
            self.assertEqual(step, last.get(number, -1) + 1, number)
            last[number] = step

    def test_the_organization_mix_is_that_of_the_visits(self) -> None:
        def mix(order: list[list[int]]) -> dict[int, int]:
            counts: dict[int, int] = {}
            for number, _ in order:
                organization = self.owner[self.shape["visits"][number]["site"]]
                counts[organization] = counts.get(organization, 0) + 1
            return counts

        self.assertEqual(mix(self.shape["order"]), mix(self.visit_order()))

    def test_the_order_is_its_own_seeded_stream(self) -> None:
        self.assertEqual(self.shape["order_seed"], 502 ^ traffic.ORDER_SEED_SALT)
        self.assertEqual(self.shape["order"], traffic.event_order(self.shape["visits"], self.shape["order_seed"]))
        self.assertNotEqual(self.shape["order"], traffic.event_order(self.shape["visits"], 1))

    def test_interleaving_breaks_the_runs_of_one_organization(self) -> None:
        recorded = self.shape["order_clustering"]
        visits = traffic.order_clustering(self.visit_order(), self.shape["visits"], self.shape["sites"])
        # Back to back, as before 2026-12-22: 27 of 30 and 43 of 60 on one organization (seed 502).
        self.assertEqual((visits["30"]["max_same_organization"], visits["60"]["max_same_organization"]), (27, 43))
        self.assertLessEqual(recorded["30"]["max_same_organization"], 16)
        self.assertLessEqual(recorded["60"]["max_same_organization"], traffic.ORGANIZATION_BODIES)
        self.assertEqual(recorded["60"]["share_over_organization_bodies"], 0.0)

    def test_k6_walks_this_order_of_this_schema(self) -> None:
        lib = (HERE / "k6/lib.js").read_text()
        self.assertIn(f'shape.schema !== "{traffic.SCHEMA}"', lib)
        self.assertIn("shape.order.map(([number, step])", lib)
        self.assertNotIn("for (const visit of shape.visits)", lib)

    def test_clustering_counts_windows_of_the_repeating_cycle(self) -> None:
        self.assertEqual(traffic.clustering([0, 0, 1, 1], 2),
                         {"max_same_organization": 2, "share_over_organization_bodies": 0.0})
        self.assertEqual(traffic.clustering([0] * 30 + [1] * 30, 30)["share_over_organization_bodies"],
                         round(18 / 60, 6))  # windows starting 26–34 and 56–4 hold ≥ 26 of one


class Refusals(unittest.TestCase):
    def test_too_few_sites_for_the_rate_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            traffic.generate(1, 4, 2, 10, TOP)

    def test_bad_counts_are_refused(self) -> None:
        for sites, organizations, visits in ((3, 4, 10), (18, 0, 10), (18, 6, 0)):
            with self.assertRaises(ValueError):
                traffic.generate(1, sites, organizations, visits, TOP)

    def test_bounded_weights_clip_and_renormalize(self) -> None:
        weights = traffic.bounded_weights([10.0, 1.0, 1.0, 1.0, 1.0], 0.3)
        self.assertAlmostEqual(sum(weights), 1.0)
        self.assertLessEqual(max(weights), 0.3 + 1e-9)


if __name__ == "__main__":
    unittest.main()
