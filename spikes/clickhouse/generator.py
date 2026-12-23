"""Deterministic, bounded server-side data generation for the 3-00 experiment.

Synthetic choices are explicit, not a model of actual customer traffic. Five
consecutive events share a daily pseudonym; source/device/nullability are chosen
per group. First 60,000 events/day anchor path cardinality before the skewed tail.
"""
from __future__ import annotations

import calendar
from collections import Counter
import re
import math
from typing import Any
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone

MONTH_ROWS = 15_000_000
FULL_ROWS = 13 * MONTH_ROWS
PROJECT = "00000000-0000-0000-0000-000000000001"
ORGANIZATION = "00000000-0000-0000-0000-000000000001"
ENVIRONMENT = "00000000-0000-0000-0000-000000000001"


@dataclass(frozen=True)
class Day:
    value: date
    rows: int
    offset: int


def current_utc_date(client: Any) -> date:
    """Use explicit DateTime UTC metadata, independent of server/session timezone."""
    return date.fromisoformat(client.scalar("SELECT toString(toDate(now('UTC')))"))


def shift_month(value: date, delta: int) -> date:
    month_number = value.year * 12 + value.month - 1 + delta
    year, month = divmod(month_number, 12)
    return date(year, month + 1, min(value.day, calendar.monthrange(year, month + 1)[1]))


def distribution(today: date, monthly_rows: int = MONTH_ROWS) -> tuple[Day, ...]:
    """Thirteen calendar months, exactly monthly_rows each, including today."""
    if monthly_rows < 1:
        raise ValueError("monthly_rows must be positive")
    first = today.replace(day=1)
    days: list[Day] = []
    offset = 0
    for month in range(-12, 1):
        start = shift_month(first, month)
        end = min(shift_month(start, 1) - timedelta(days=1), today)
        count = (end - start).days + 1
        quotient, remainder = divmod(monthly_rows, count)
        for index in range(count):
            rows = quotient + (index < remainder)
            days.append(Day(start + timedelta(days=index), rows, offset))
            offset += rows
    return tuple(days)


def identifier(value: str) -> str:
    if not re.fullmatch(r"[a-z][a-z0-9_]{0,62}", value):
        raise ValueError("unsafe SQL identifier")
    return value


def insert_sql(database: str, *, table: str = "events_raw") -> str:
    """All external values are typed ClickHouse parameters; names are validated."""
    database, table = identifier(database), identifier(table)
    return f"""INSERT INTO {database}.{table}
WITH number + {{start:UInt64}} AS n, n + {{offset:UInt64}} AS identity,
 intDiv(n,5) AS visitor_group, n % 5 AS step,
 sipHash64(visitor_group, {{seed:UInt64}}, {{day:Date}},{{project:String}},{{environment:String}}) AS group_hash,
 sipHash64(identity, {{seed:UInt64}}) AS event_hash,
 toDateTime64({{day:Date}},6,'UTC') + toIntervalMicrosecond(
   intDiv(visitor_group * 80000000000, greatest(toUInt64(1),intDiv({{day_rows:UInt64}}+4,5)))
   + step * 120000000) AS accepted,
 toDateTime64(accepted-toIntervalSecond(if(event_hash%100<5,1800,event_hash%120)),3,'UTC') AS occurred_normalized,
 if(n < 60000,n,if(event_hash%100<85,event_hash%100,event_hash%60000)) AS path_number
SELECT
 toUUID('{ORGANIZATION}'), toUUID({{project:String}}), toUUID({{environment:String}}),
 toUInt64(1), if(group_hash%100<8,'trusted_server','public_browser'),
 lower(hex(SHA256(concat(toString({{seed:UInt64}}),':',toString(identity))))),
 accepted, {{day:Date}}, 'UTC', toUInt16(step), toUInt64(intDiv(identity,100)),
 toInt64(identity), toUInt64(9223372036854775807)-identity,
 toUInt16(1),toUInt8(1),toUInt16(1),toUInt32(1+intDiv(identity,10000000)),
 if(group_hash%100<11,NULL,toNullable(sipHash64(visitor_group,{{day:Date}},{{seed:UInt64}},{{project:String}},{{environment:String}}))),
 multiIf(step=0 OR step=4,'pageview',step=1,'product',step=2,'checkout','purchase'),
 occurred_normalized,
 if(event_hash%1000=999,accepted,greatest(toDateTime64({{day:Date}},6,'UTC'),
   accepted-toIntervalSecond(900),least(toDateTime64(occurred_normalized,6,'UTC'),accepted))),
 event_hash%100<5, event_hash%1000=999, 'shop.example.test',
 concat('/p/',lower(hex(sipHash64(path_number,{{seed:UInt64}})))),
 if(group_hash%4=0,'','search.example.test'),if(group_hash%4=0,'','Search'),
 if(group_hash%3=0,'','newsletter'),if(group_hash%3=0,'','email'),
 if(group_hash%3=0,'',concat('campaign-',toString(group_hash%64))),
 if(group_hash%3=0,'',concat('term-',toString(group_hash%256))),
 if(group_hash%3=0,'',concat('creative-',toString(group_hash%128))), '',
 ['Chrome','Safari','Firefox','Edge'][1+group_hash%4],
 ['Windows','macOS','Android','iOS'][1+group_hash%4],
 toUInt16(120+group_hash%12),toUInt16(10+group_hash%8),
 if(group_hash%100=99,'bot',if(group_hash%3=0,'mobile','desktop')),
 if(event_hash%10<3,map(),map('plan',['free','pro','team'][1+event_hash%3],
   'campaign_tag',concat('segment-',toString(event_hash%4096)),
   'sku',concat('sku-',toString(event_hash%2048)))),
 if(event_hash%20=0,map('email',toUInt16(1)),map()),
 if(event_hash%10=0,map('campaign_tag',toUInt16(1),'safe_key',toUInt16(1)),map()),
 if(event_hash%25=0,['campaign_tag','safe_key'],[]),
 group_hash%100<8, if(group_hash%100=99,'bot','billable')
FROM numbers({{rows:UInt64}})"""


@dataclass(frozen=True)
class FunnelEvent:
    day: date
    visitor: int
    accepted: datetime
    batch: int
    event_id: str
    raw: datetime
    name: str

    def json_row(self) -> dict[str, str | int]:
        return {"analytic_date":str(self.day),"visitor_id":self.visitor,
                "accepted_at":self.accepted.isoformat(),"batch_index":self.batch,
                "event_id":self.event_id,"t_raw":self.raw.isoformat(),"name":self.name}


def funnel_cases() -> tuple[tuple[str,tuple[FunnelEvent,...],tuple[int,int,int]],...]:
    """Hand-calculated adversarial outcomes, independent of the SQL state fold."""
    start = datetime(2026,11,12,tzinfo=timezone.utc)

    def event(name: str, seconds: float, *, raw: float | None = None,
              batch: int = 0, event_id: str = "a", day_offset: int = 0) -> FunnelEvent:
        accepted = start+timedelta(days=day_offset,seconds=seconds)
        return FunnelEvent(accepted.date(),1,accepted,batch,event_id,
                           start+timedelta(days=day_offset,seconds=seconds if raw is None else raw),name)

    return (
        ("wrong_order",(event("purchase",0),event("checkout",1),event("pageview",2)),(1,0,0)),
        ("restart_step1",(event("pageview",0),event("pageview",3000),
                          event("checkout",4200),event("purchase",4800)),(1,1,1)),
        ("exact_hour",(event("pageview",0),event("checkout",3599),event("purchase",3600)),(1,1,1)),
        ("hour_plus_microsecond",(event("pageview",0),event("checkout",3599),
                                 event("purchase",3600.000001)),(1,1,0)),
        ("batch_precedes_id",(event("purchase",0,batch=2,event_id="a"),
                              event("checkout",0,batch=1,event_id="b"),
                              event("pageview",0,batch=0,event_id="z")),(1,1,1)),
        ("event_id_breaks_tie",(event("purchase",0,event_id="c"),event("checkout",0,event_id="b"),
                               event("pageview",0,event_id="a")),(1,1,1)),
        ("monotonic_effective_time",(event("pageview",0),event("checkout",3599),
             event("product",3600.000001),event("purchase",3601,raw=3599)),(1,1,0)),
        ("visitor_day_separation",(event("pageview",86399),event("checkout",0,day_offset=1),
                                   event("purchase",1,day_offset=1)),(1,0,0)),
    )


def reference_funnel(events: tuple[FunnelEvent,...]) -> tuple[int,int,int]:
    """Exhaustive chain search with running-max time; small fixtures only."""
    groups = {(event.day,event.visitor) for event in events}
    levels: list[int] = []
    for day,visitor in groups:
        ordered = sorted((event for event in events if event.day==day and event.visitor==visitor),
                         key=lambda event:(event.accepted,event.batch,event.event_id.encode()))
        effective: list[datetime] = []
        for event in ordered:
            effective.append(max(event.raw,effective[-1]) if effective else event.raw)

        def search(position: int, step: int, first: datetime) -> int:
            if step==3:
                return 3
            name = ("pageview","checkout","purchase")[step]
            choices = [search(index+1,step+1,first) for index in range(position,len(ordered))
                       if ordered[index].name==name and effective[index]-first<=timedelta(hours=1)]
            return max([step,*choices])

        levels.append(max([0,*[search(index+1,1,effective[index]) for index,event in enumerate(ordered)
                              if event.name=="pageview"]]))
    return (sum(level>=1 for level in levels),sum(level>=2 for level in levels),
            sum(level>=3 for level in levels))


def normalized_raw(accepted: datetime, occurred: datetime, day_start: datetime,
                   clock_skew: bool = False) -> datetime:
    normalized = occurred.replace(microsecond=occurred.microsecond//1000*1000)
    return accepted if clock_skew else max(day_start,accepted-timedelta(minutes=15),min(normalized,accepted))


def validate_seeded_reports(client: Any, database: str, today: date, days: tuple[Day,...],
                            raw_start: date, queries: dict[str,str], settings: dict[str,Any]) -> dict[str,Any]:
    """Independent raw reductions before timing; seeded traffic has one visit/group."""
    db = identifier(database)
    base = {"organization":ORGANIZATION,"project":PROJECT,"environment":ENVIRONMENT,"today":str(today)}
    dashboard_start = today-timedelta(days=29)
    scope = "organization_id={organization:UUID} AND project_id={project:UUID} AND environment_id={environment:UUID} AND generation=1"
    common = f"FROM {db}.events_raw FINAL WHERE {scope} AND device_type!='bot' AND bill_class!='diagnostic' "
    expected_dashboard = client.rows(
        "SELECT sum(visitors) AS visitors,sum(pageviews) AS pageviews,sum(events) AS events,sum(server_events) AS server_events FROM ("
        "SELECT analytic_date,uniqExactIf(visitor_id,source_class='public_browser' AND visitor_id IS NOT NULL) AS visitors,"
        "countIf(source_class='public_browser' AND name='pageview') AS pageviews,"
        "countIf(source_class='public_browser' AND name!='pageview') AS events,countIf(source_class='trusted_server') AS server_events "
        +common+"AND analytic_date>={from:Date} AND analytic_date<={today:Date} GROUP BY analytic_date)",
        params={**base,"from":str(dashboard_start)},settings=settings,timeout=3660)
    actual_dashboard = client.rows(queries["dashboard"],params={**base,"from":str(dashboard_start)},settings=settings,timeout=3660)
    if expected_dashboard!=actual_dashboard:
        raise AssertionError(f"dashboard differs from independent raw reduction:{expected_dashboard}/{actual_dashboard}")
    raw_groups = ("SELECT analytic_date,visitor_id,countIf(name='pageview') AS pv,countIf(name='checkout') AS checkout,"
        "countIf(name='purchase') AS purchase,argMin(browser,tuple(accepted_at,batch_index,event_id)) AS browser,"
        "argMin(referrer_source,tuple(accepted_at,batch_index,event_id)) AS source,"
        "toUInt64(dateDiff('microsecond',argMin(t_raw,tuple(accepted_at,batch_index,event_id)),max(t_raw))) AS duration_us "
        +common+"AND source_class='public_browser' AND visitor_id IS NOT NULL AND analytic_date>={from:Date} "
        "AND analytic_date<={today:Date} GROUP BY analytic_date,visitor_id")
    params = {**base,"from":str(raw_start)}
    funnel = client.rows("SELECT countIf(pv>0) AS step1,countIf(pv>0 AND checkout>0) AS step2,"
                        "countIf(pv>0 AND checkout>0 AND purchase>0) AS step3 FROM ("+raw_groups+")",
                        params=params,settings=settings,timeout=3660)
    actual_funnel = client.rows(queries["funnel"],params=params,settings=settings,timeout=3660)
    visits = client.rows("SELECT count() AS visits,sum(pv) AS pageviews,sum(duration_us) AS duration_us FROM ("+
                         raw_groups+") WHERE browser='Firefox' AND source='Search' AND purchase>0",
                         params=params,settings=settings,timeout=3660)
    actual_visits = client.rows(queries["multifilter"],params=params,settings=settings,timeout=3660)
    if funnel!=actual_funnel or visits!=actual_visits:
        raise AssertionError(f"seeded funnel/visit result mismatch:{funnel}/{actual_funnel};{visits}/{actual_visits}")
    totals: Counter[str] = Counter()
    for day in days:
        if not shift_month(today,-12)<=day.value<today:
            continue
        rows = client.rows("SELECT path,count() AS score,countIf(source_class='public_browser' AND name='pageview') AS pv "+
            common+"AND analytic_date={day:Date} GROUP BY path",params={**base,"day":str(day.value)},settings=settings,timeout=3660)
        ranked = sorted(rows,key=lambda row:(-int(row["score"]),row["path"]))
        for rank,row in enumerate(ranked):
            totals[row["path"] if rank<50000 else "(other)"] += int(row["pv"])
    expected_paths = [{"value":key,"pageviews":value} for key,value in sorted(
        totals.items(),key=lambda item:(-item[1],item[0]))[:100] if value>0]
    actual_paths = client.rows(queries["paths"],params={**base,"from":str(shift_month(today,-12))},settings=settings,timeout=3660)
    if expected_paths!=actual_paths:
        raise AssertionError("path top100 differs from independent per-day raw topK folding")
    return {"dashboard":actual_dashboard,"funnel":actual_funnel,"multifilter":actual_visits,
            "paths":actual_paths,"raw_reference":"independent reductions, before timing; no API implementation claim"}



def choose_builder_day(days: tuple[Day,...], today: date) -> Day:
    candidates = [day for day in days if day.value<today and 0<day.rows<=1_700_000-199]
    if not candidates:
        raise ValueError("no closed day leaves a nonempty share for all199 additional projects")
    return max(candidates,key=lambda day:day.value)


def parts_accepted(full_scale: bool, cycles: int, seconds: float, cycle_work: list[float],
                   peak: int, boundaries_valid: bool) -> bool:
    return (full_scale and cycles>=300 and seconds>=2*cycles and len(cycle_work)==cycles and
            max(cycle_work,default=float("inf"))<=2 and peak<5000 and boundaries_valid)


def merge_query_logs(client: Any, samples: list[dict[str,Any]]) -> tuple[list[dict[str,Any]],str | None]:
    """Keep incomplete/ambiguous log collection as measurement errors with raw samples."""
    try:
        client.query("SYSTEM FLUSH LOGS")
        identifiers = [row["query_id"] for row in samples if "query_id" in row]
        logs = client.rows("SELECT query_id,type,query_duration_ms,read_rows,read_bytes,memory_usage,"
            "exception_code,exception FROM system.query_log WHERE query_id IN {ids:Array(String)} "
            "AND type IN ('QueryFinish','ExceptionWhileProcessing','ExceptionBeforeStart')",params={"ids":identifiers})
        error = None
    except Exception as failure:
        logs,error = [],str(failure)
    grouped = {identifier:[row for row in logs if row["query_id"]==identifier]
               for identifier in {row.get("query_id") for row in samples}}
    return [{**row,"server_rows":grouped.get(row.get("query_id"),[]),
             "server":grouped[row["query_id"]][0] if len(grouped.get(row.get("query_id"),[]))==1 else None}
            for row in samples],error


def measurement_verdict(samples: list[dict[str,Any]], memory_limit: int, row_limit: int) -> str:
    conclusions: list[str] = []
    for sample in samples:
        server = sample.get("server")
        if not server or server.get("query_id")!=sample.get("query_id"):
            conclusions.append("ERROR")
            continue
        try:
            metrics = {key:float(server[key]) for key in
                       ("query_duration_ms","read_rows","read_bytes","memory_usage","exception_code")}
            if any(not math.isfinite(value) or value<0 for value in metrics.values()):
                raise ValueError("invalid metric")
        except (KeyError,TypeError,ValueError,OverflowError):
            conclusions.append("ERROR")
            continue
        code = sample.get("engine_code")
        if sample.get("status")!=200:
            conclusions.append("REFUTED" if code in {159,241} and metrics["exception_code"]==code
                               and sample.get("response_body") else "ERROR")
        elif sample.get("error") or metrics["exception_code"]!=0:
            conclusions.append("ERROR")
        elif metrics["memory_usage"]>memory_limit or metrics["read_rows"]>row_limit:
            conclusions.append("REFUTED")
        else:
            conclusions.append("PASS")
    return "ERROR" if not conclusions or "ERROR" in conclusions else "REFUTED" if "REFUTED" in conclusions else "PASS"


def performance_verdict(reports: dict[str,dict[str,Any]], full_scale: bool) -> str:
    if not reports or any(report["verdict"]=="ERROR" for report in reports.values()):
        return "ERROR"
    if not full_scale or any(report["verdict"]=="REFUTED" or not report["passed"] for report in reports.values()):
        return "REFUTED"
    return "PASS"


def server_seconds(samples: list[dict[str,Any]]) -> list[float]:
    values: list[float] = []
    for sample in samples:
        try:
            seconds = float(sample["server"]["query_duration_ms"])/1000
        except (KeyError,TypeError,ValueError,OverflowError):
            continue
        if math.isfinite(seconds) and seconds>=0:
            values.append(seconds)
    return values
