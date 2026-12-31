import { randomUUID } from "node:crypto";
import { expect, test, type Browser, type Page } from "@playwright/test";

import {
  acceptedEvents, breakdownRows, demoPage, demoStand, ingestResults, newVisitor, openDemoOverview, overviewPath, visitorsOf, waitForReportScreen, waitForWatermark,
  type DemoStand,
} from "../e2e-shared/report-live-flow";
import { useDemoSession } from "../e2e-shared/live-session";

/**
 * 4-01 live overview on the local staging stand: the demo site's SDK sends a
 * pageview with a campaign of this run; once the API's `processed_until`
 * passes its acknowledgement, the owner logs in, picks the project, sees the
 * overview with non-zero numbers and the campaign in its card, opens «Все» of
 * the card and comes Back to the same overview, period and context.
 */

/** A guard against a stand flooded by other runs: past this the card is not ours to lead. */
const MAX_VISITORS_PER_ROUND = 10;
const LEAD_ROUNDS = 3;

const card = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const periodLine = (page: Page) => page.getByRole("button", { name: /^Свои даты:\s.+\d{4}$/u });

async function kpiValue(page: Page, label: string): Promise<number> {
  const item = page.getByRole("list", { name: "Показатели" }).getByRole("listitem").filter({ has: page.getByRole("button", { name: label, exact: true }) });
  // The number of MetricValue (its «≈» and spoken prefix carry no digits), not the selected button, which is bold too.
  const text = await item.locator(".kpi-value .precise-value").first().textContent();
  return Number.parseInt((text ?? "").replace(/\D/g, ""), 10);
}

/** One new visitor lands on the demo site from the campaign; returns the moment its pageview was accepted. */
async function visitFromCampaign(browser: Browser, stand: DemoStand, campaign: string): Promise<Date> {
  const visitor = await newVisitor(browser);
  try {
    const demo = await visitor.newPage();
    const collected = ingestResults(demo, stand);
    await demo.goto(demoPage(stand, `/?${new URLSearchParams({ utm_source: "live-e2e", utm_campaign: campaign }).toString()}`));
    return await acceptedEvents(collected, 1);
  } finally {
    await visitor.close();
  }
}

/**
 * The card shows only the top campaigns, and the other live journeys of the
 * run share the demo project (hostile strings sends six campaigns of one
 * visitor each), so the campaign gets visitors until getBreakdownReport puts
 * it strictly first: a tie leaves its place to the order of equal rows.
 */
async function leadCampaigns(browser: Browser, page: Page, stand: DemoStand, campaign: string): Promise<void> {
  for (let round = 0; round < LEAD_ROUNDS; round += 1) {
    const rows = await breakdownRows(page.request, stand, "utm_campaign");
    const own = visitorsOf(rows.find((row) => row.value === campaign));
    const rival = Math.max(0, ...rows.filter((row) => row.value !== campaign).map(visitorsOf));
    if (own > rival) return;
    const needed = rival - own + 1;
    expect(needed, `visitors to lead utm_campaign (rival ${rival})`).toBeLessThanOrEqual(MAX_VISITORS_PER_ROUND);
    let acceptedBy = new Date(0);
    for (let visit = 0; visit < needed; visit += 1) acceptedBy = await visitFromCampaign(browser, stand, campaign);
    await waitForWatermark(page.request, stand, acceptedBy);
  }
  throw new Error(`${campaign} does not lead utm_campaign after ${LEAD_ROUNDS} rounds`);
}

test("live overview: non-zero numbers after the watermark, «Все» of a card and Back to the same overview", async ({ browser, page }) => {
  const stand = demoStand();
  // A dot keeps the value from looking like a token: ingest redacts 32+ characters of [A-Za-z0-9+/_=-] (pii.rs).
  const campaign = `overview.${randomUUID()}`;

  await useDemoSession(page);
  await leadCampaigns(browser, page, stand, campaign);

  await openDemoOverview(page, stand);
  await page.getByRole("group", { name: "Готовые периоды" }).getByRole("button", { name: "7 дней" }).click();
  // The checkbox follows the URL, so its state changes after the navigation, not on the click itself.
  await page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" }).click();
  await expect(page).toHaveURL(/[?&]compare=previous_period(?:&|$)/);
  await expect(page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toBeChecked();
  await waitForReportScreen(page, "Обзор проекта");
  expect(await kpiValue(page, "Просмотры")).toBeGreaterThan(0);
  expect(await kpiValue(page, "Визиты")).toBeGreaterThan(0);

  const sources = card(page, "Источники");
  await sources.getByRole("tab", { name: "Кампании" }).click();
  await expect(sources.getByRole("table").getByRole("rowheader", { name: campaign })).toBeVisible();
  const overviewUrl = page.url();
  const period = await periodLine(page).textContent();
  expect(overviewUrl).toMatch(/[?&]compare=previous_period(?:&|$)/);

  await sources.getByRole("link", { name: "Все — Кампании" }).click();
  await waitForReportScreen(page, "UTM-кампания");
  await expect(page).toHaveURL(/\/reports\/utm_campaign\?/);
  await expect(page.getByRole("table").getByRole("rowheader", { name: campaign })).toBeVisible();
  await expect(periodLine(page)).toHaveText(period ?? "");
  await expect(page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toBeChecked();

  await page.goBack();
  expect(page.url()).toBe(overviewUrl);
  expect(new URL(page.url()).pathname).toBe(overviewPath(stand));
  await waitForReportScreen(page, "Обзор проекта");
  await expect(periodLine(page)).toHaveText(period ?? "");
  await expect(page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toBeChecked();
  // The card's tab is screen state, not context: it opens on its first tab again.
  await card(page, "Источники").getByRole("tab", { name: "Кампании" }).click();
  await expect(card(page, "Источники").getByRole("table").getByRole("rowheader", { name: campaign })).toBeVisible();
});
