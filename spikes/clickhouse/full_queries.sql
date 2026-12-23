-- Named templates; __DB__ is a validated identifier. All data uses parameters.
-- query: ordered
WITH effective AS (
 SELECT *,max(t_raw) OVER (
  PARTITION BY project_id,environment_id,analytic_date,visitor_id
  ORDER BY accepted_at,batch_index,event_id ROWS UNBOUNDED PRECEDING) AS t_eff
 FROM __DB__.events_raw FINAL
 WHERE analytic_date={day:Date} AND source_class='public_browser'
 AND visitor_id IS NOT NULL AND device_type!='bot' AND bill_class!='diagnostic'
), previous AS (
 SELECT *,lagInFrame(t_eff,1,t_eff) OVER (
  PARTITION BY project_id,environment_id,analytic_date,visitor_id
  ORDER BY accepted_at,batch_index,event_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS previous_eff
 FROM effective
)
SELECT *,toUInt16(1+sum(toUInt8(dateDiff('microsecond',previous_eff,t_eff)>1800000000)) OVER (
 PARTITION BY project_id,environment_id,analytic_date,visitor_id
 ORDER BY accepted_at,batch_index,event_id ROWS UNBOUNDED PRECEDING)) AS visit_no
FROM previous
-- query: visits
SELECT organization_id,project_id,environment_id,generation,analytic_date,toUInt16(1),
 assumeNotNull(visitor_id),visit_no,min(t_eff),max(t_eff),toUInt32(count()),
 toUInt32(countIf(name='pageview')),count()=1 AND countIf(name='pageview')=1,
 toUInt64(dateDiff('microsecond',min(t_eff),max(t_eff))),
 if(countIf(name='pageview')>0,argMinIf(path,tuple(accepted_at,batch_index,event_id),name='pageview'),''),
 if(countIf(name='pageview')>0,argMaxIf(path,tuple(accepted_at,batch_index,event_id),name='pageview'),''),
 argMin(referrer_host,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(referrer_source,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(utm_source,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(utm_medium,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(utm_campaign,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(utm_term,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(utm_content,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(ref,tuple(name!='pageview',accepted_at,batch_index,event_id)),
 argMin(browser,tuple(accepted_at,batch_index,event_id)),argMin(os,tuple(accepted_at,batch_index,event_id)),
 argMin(device_type,tuple(accepted_at,batch_index,event_id)),groupUniqArray(path),groupUniqArray(name)
FROM __DB__.build_events
GROUP BY organization_id,project_id,environment_id,generation,analytic_date,visitor_id,visit_no
-- query: agg_day
WITH raw_counts AS (
 SELECT organization_id,project_id,environment_id,generation,analytic_date,
 uniqExactIf(visitor_id,source_class='public_browser' AND visitor_id IS NOT NULL) AS visitors,
 countIf(source_class='public_browser' AND name='pageview') AS pageviews,
 countIf(source_class='public_browser' AND name!='pageview') AS events,
 countIf(source_class='trusted_server') AS server_events
 FROM __DB__.events_raw FINAL WHERE analytic_date={day:Date} AND device_type!='bot' AND bill_class!='diagnostic'
 GROUP BY organization_id,project_id,environment_id,generation,analytic_date
), visit_counts AS (
 SELECT project_id,environment_id,analytic_date,count() AS visits,sum(pageviews) AS visit_pageviews,
 countIf(is_bounce) AS bounces,sum(duration_us) AS duration_us
 FROM __DB__.visits WHERE analytic_date={day:Date} GROUP BY project_id,environment_id,analytic_date
)
SELECT r.organization_id,r.project_id,r.environment_id,r.generation,r.analytic_date,
 toUInt16(1),toUInt32(1),toUInt64(1),toInt64(1),now(),r.visitors,
 coalesce(v.visits,0),r.pageviews,r.events,r.server_events,
 coalesce(v.visit_pageviews,0),coalesce(v.bounces,0),coalesce(v.duration_us,0)
FROM raw_counts r LEFT JOIN visit_counts v USING(project_id,environment_id,analytic_date)
-- query: agg_15m
WITH rows AS (
 SELECT organization_id,project_id,environment_id,generation,analytic_date,
 toStartOfFifteenMinutes(accepted_at) AS bucket_utc,
 countIf(source_class='public_browser' AND name='pageview') AS pageviews,
 countIf(source_class='public_browser' AND name!='pageview') AS events,
 countIf(source_class='trusted_server') AS server_events,toUInt64(0) AS visits,
 toUInt64(0) AS visit_pageviews,toUInt64(0) AS bounces,toUInt64(0) AS duration_us
 FROM __DB__.events_raw FINAL WHERE analytic_date={day:Date} AND device_type!='bot' AND bill_class!='diagnostic'
 GROUP BY organization_id,project_id,environment_id,generation,analytic_date,bucket_utc
 UNION ALL
 SELECT organization_id,project_id,environment_id,generation,analytic_date,
 toStartOfFifteenMinutes(t_first),toUInt64(0),toUInt64(0),toUInt64(0),count(),sum(pageviews),
 countIf(is_bounce),sum(duration_us) FROM __DB__.visits WHERE analytic_date={day:Date}
 GROUP BY organization_id,project_id,environment_id,generation,analytic_date,toStartOfFifteenMinutes(t_first)
)
SELECT organization_id,project_id,environment_id,generation,analytic_date,toUInt16(1),bucket_utc,
 sum(pageviews),sum(events),sum(server_events),sum(visits),sum(visit_pageviews),sum(bounces),sum(duration_us)
FROM rows GROUP BY organization_id,project_id,environment_id,generation,analytic_date,bucket_utc
-- query: dimension_values
SELECT r.organization_id AS organization_id,r.project_id AS project_id,
 r.environment_id AS environment_id,r.generation AS generation,r.analytic_date AS analytic_date,
 r.source_class AS source_class,r.visitor_id AS visitor_id,ifNull(e.visit_no,toUInt16(0)) AS visit_no,r.event_id AS event_id,r.name AS name,
 ifNull(v.pageviews,0) AS visit_pageviews,ifNull(v.is_bounce,0) AS is_bounce,
 ifNull(v.duration_us,0) AS duration_us,pair.1 AS dimension,pair.2 AS value
FROM __DB__.events_raw AS r FINAL
LEFT JOIN __DB__.build_events e ON r.project_id=e.project_id AND r.environment_id=e.environment_id
 AND r.event_id=e.event_id AND r.accepted_at=e.accepted_at AND r.source_class=e.source_class
LEFT JOIN __DB__.visits v ON r.project_id=v.project_id AND r.environment_id=v.environment_id
 AND r.analytic_date=v.analytic_date AND r.visitor_id=v.visitor_id AND e.visit_no=v.visit_no
ARRAY JOIN arrayConcat(
 [('path',r.path),('name',toString(r.name)),('entry_path',ifNull(v.entry_path,'')),
 ('exit_path',ifNull(v.exit_path,'')),('browser',ifNull(toString(v.browser),toString(r.browser))),
 ('os',ifNull(toString(v.os),toString(r.os))),('device_type',ifNull(toString(v.device_type),toString(r.device_type))),
 ('referrer_host',ifNull(toString(v.referrer_host),toString(r.referrer_host))),
 ('referrer_source',ifNull(toString(v.referrer_source),toString(r.referrer_source))),
 ('utm_source',ifNull(toString(v.utm_source),toString(r.utm_source))),
 ('utm_medium',ifNull(toString(v.utm_medium),toString(r.utm_medium))),
 ('utm_campaign',ifNull(toString(v.utm_campaign),toString(r.utm_campaign))),
 ('utm_term',ifNull(v.utm_term,r.utm_term)),('utm_content',ifNull(v.utm_content,r.utm_content))],
 arrayMap(k -> (concat('prop:',k),r.properties[k]),mapKeys(r.properties))) AS pair
WHERE r.analytic_date={day:Date} AND r.device_type!='bot' AND r.bill_class!='diagnostic'
-- query: agg_dim_daily
WITH ranked AS (
 SELECT project_id,environment_id,dimension,value,
 row_number() OVER (PARTITION BY project_id,environment_id,dimension ORDER BY count() DESC,value) AS rank,
 count() OVER (PARTITION BY project_id,environment_id,dimension) AS cardinality
 FROM __DB__.build_dimension_values GROUP BY project_id,environment_id,dimension,value
), matches AS (
 SELECT d.organization_id,d.project_id,d.environment_id,d.generation,d.analytic_date,d.source_class,
 d.dimension,if(r.rank>multiIf(startsWith(d.dimension,'prop:'),1000,d.dimension='path',50000,10000),
 '(other)',d.value) AS folded,d.visitor_id,d.visit_no,
 if(d.visit_no=0,d.event_id,'') AS anonymous_event,
 countIf(d.source_class='trusted_server' OR (d.source_class='public_browser' AND d.name!='pageview')) AS events,
 countIf(d.source_class='public_browser' AND d.name='pageview') AS pageviews,
 any(d.visit_pageviews) AS visit_pageviews,any(d.is_bounce) AS is_bounce,any(d.duration_us) AS duration_us
 FROM __DB__.build_dimension_values d INNER JOIN ranked r
 ON d.project_id=r.project_id AND d.environment_id=r.environment_id AND d.dimension=r.dimension AND d.value=r.value
 WHERE NOT startsWith(d.dimension,'prop:') OR r.cardinality<=100000
 GROUP BY d.organization_id,d.project_id,d.environment_id,d.generation,d.analytic_date,d.source_class,
 d.dimension,folded,d.visitor_id,d.visit_no,anonymous_event
)
SELECT organization_id,project_id,environment_id,generation,analytic_date,toUInt16(1),dimension,source_class,
 folded,sum(events),sum(pageviews),countIf(visit_no>0),sum(visit_pageviews),sum(is_bounce),sum(duration_us),
 uniqExactIf(visitor_id,visitor_id IS NOT NULL)
FROM matches GROUP BY organization_id,project_id,environment_id,generation,analytic_date,dimension,source_class,folded
-- query: diag_daily
SELECT organization_id,project_id,environment_id,generation,analytic_date,pair.1,pair.2,sum(pair.3)
FROM __DB__.events_raw FINAL
ARRAY JOIN arrayConcat(
 arrayMap(k->('redaction_rule',k,toUInt64(redacted_rules[k])),mapKeys(redacted_rules)),
 arrayMap(k->('redacted_key',k,toUInt64(redacted_keys[k])),mapKeys(redacted_keys)),
 arrayMap(k->('removed_key',k,toUInt64(1)),removed_keys),
 if(device_type='bot',[('bot_events','',toUInt64(1))],[]),
 if(visitor_id IS NULL AND source_class='public_browser',[('no_visitor_events','',toUInt64(1))],[])) AS pair
WHERE analytic_date={day:Date}
GROUP BY organization_id,project_id,environment_id,generation,analytic_date,pair.1,pair.2
-- query: dashboard
SELECT sum(visitors) AS visitors,sum(pageviews) AS pageviews,sum(events) AS events,sum(server_events) AS server_events
FROM (
 SELECT visitors,pageviews,events,server_events FROM __DB__.agg_day
 WHERE organization_id={organization:UUID} AND project_id={project:UUID}
 AND environment_id={environment:UUID} AND generation=1 AND analytic_date>={from:Date} AND analytic_date<{today:Date}
 UNION ALL
 SELECT uniqExactIf(visitor_id,source_class='public_browser' AND visitor_id IS NOT NULL),
 countIf(source_class='public_browser' AND name='pageview'),
 countIf(source_class='public_browser' AND name!='pageview'),countIf(source_class='trusted_server')
 FROM __DB__.events_raw FINAL WHERE organization_id={organization:UUID} AND project_id={project:UUID}
 AND environment_id={environment:UUID} AND generation=1 AND analytic_date={today:Date}
 AND device_type!='bot' AND bill_class!='diagnostic'
)
-- query: paths
SELECT value,sum(pageviews) AS pageviews FROM __DB__.agg_dim_daily
WHERE organization_id={organization:UUID} AND project_id={project:UUID} AND environment_id={environment:UUID}
AND generation=1 AND dimension='path' AND source_class='public_browser'
AND analytic_date>={from:Date} AND analytic_date<{today:Date}
GROUP BY value HAVING pageviews>0 ORDER BY pageviews DESC,value LIMIT 100
-- query: multifilter
WITH today_events AS (__ORDERED_TODAY__),
 today_visits AS (
 SELECT argMin(browser,tuple(accepted_at,batch_index,event_id)) AS browser,
 argMin(referrer_source,tuple(name!='pageview',accepted_at,batch_index,event_id)) AS referrer_source,
 groupUniqArray(name) AS event_names,countIf(name='pageview') AS pageviews,
 toUInt64(dateDiff('microsecond',min(t_eff),max(t_eff))) AS duration_us
 FROM today_events WHERE organization_id={organization:UUID} AND project_id={project:UUID}
 AND environment_id={environment:UUID} AND generation=1 GROUP BY visitor_id,visit_no
), selected AS (
 SELECT pageviews,duration_us FROM __DB__.visits WHERE organization_id={organization:UUID}
 AND project_id={project:UUID} AND environment_id={environment:UUID} AND generation=1
 AND analytic_date>={from:Date} AND analytic_date<{today:Date}
 AND browser='Firefox' AND referrer_source='Search' AND has(event_names,'purchase')
 UNION ALL
 SELECT pageviews,duration_us FROM today_visits
 WHERE browser='Firefox' AND referrer_source='Search' AND has(event_names,'purchase')
)
SELECT count() AS visits,sum(pageviews) AS pageviews,sum(duration_us) AS duration_us FROM selected
-- query: funnel
WITH effective AS (
 SELECT analytic_date,visitor_id,name,accepted_at,batch_index,event_id,
 max(t_raw) OVER (PARTITION BY analytic_date,visitor_id ORDER BY accepted_at,batch_index,event_id
 ROWS UNBOUNDED PRECEDING) AS t_eff
 FROM __DB__.events_raw FINAL WHERE organization_id={organization:UUID} AND project_id={project:UUID}
 AND environment_id={environment:UUID} AND generation=1 AND analytic_date>={from:Date} AND analytic_date<={today:Date}
 AND source_class='public_browser' AND visitor_id IS NOT NULL AND device_type!='bot' AND bill_class!='diagnostic'
), days AS (
 SELECT analytic_date,visitor_id,arraySort(x->(x.1,x.2,x.3),
 groupArray((accepted_at,batch_index,event_id,toUnixTimestamp64Micro(t_eff),toString(name)))) AS ordered
 FROM effective GROUP BY analytic_date,visitor_id
), levels AS (
 SELECT arrayFold((state,e)->tuple(
  if(e.5='pageview',e.4,state.1),
  if(e.5='checkout' AND state.1>=0 AND e.4-state.1<=3600000000,state.1,state.2),
  if(e.5='purchase' AND state.2>=0 AND e.4-state.2<=3600000000,toInt64(1),state.3)),
 ordered,tuple(toInt64(-1),toInt64(-1),toInt64(0))) AS state
 FROM days
)
SELECT countIf(state.1>=0) AS step1,countIf(state.2>=0) AS step2,countIf(state.3=1) AS step3 FROM levels
-- query: funnel_fixture_input
SELECT {organization:UUID} AS organization_id,{project:UUID} AS project_id,
 {environment:UUID} AS environment_id,toUInt64(1) AS generation,
 toDate(JSONExtractString(event,'analytic_date')) AS analytic_date,
 toNullable(JSONExtractUInt(event,'visitor_id')) AS visitor_id,
 parseDateTime64BestEffort(JSONExtractString(event,'accepted_at'),6,'UTC') AS accepted_at,
 toUInt16(JSONExtractUInt(event,'batch_index')) AS batch_index,
 JSONExtractString(event,'event_id') AS event_id,
 parseDateTime64BestEffort(JSONExtractString(event,'t_raw'),6,'UTC') AS t_raw,
 JSONExtractString(event,'name') AS name,'public_browser' AS source_class,
 'desktop' AS device_type,'billable' AS bill_class
FROM (SELECT arrayJoin(JSONExtractArrayRaw({fixture:String})) AS event)
