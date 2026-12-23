import { minuteFormat, type RealtimeMinute } from "@/lib/reports/realtime-format";

/**
 * Pageviews per minute for the last 30 minutes (4-13 S6). A minute fully
 * covered by a data gap is `null` and drawn as a hatched «Данные недоступны»
 * column, never as zero. The picture is one `role="img"` with a summary; the
 * exact numbers are in a table under it. Nothing here is a live region: the
 * screen announces one «Обновлено» line instead of every bar.
 */

const WIDTH = 600;
const HEIGHT = 160;
const BAR_GAP = 2;
const GAP_LABEL = "Данные недоступны";

export function RealtimeChart({ minutes, timezone }: { readonly minutes: readonly RealtimeMinute[]; readonly timezone: string }) {
  const time = minuteFormat(timezone);
  const top = Math.max(1, ...minutes.map((minute) => minute.pageviews ?? 0));
  const barWidth = WIDTH / Math.max(1, minutes.length);
  const first = minutes[0];
  const last = minutes.at(-1);
  const gaps = minutes.filter((minute) => minute.pageviews === null).length;
  const summary = first === undefined || last === undefined ? "Нет минут" : `Просмотры по минутам с ${time(first.minute)} до ${time(last.minute)}, максимум ${top} в минуту${gaps > 0 ? `, ${gaps} мин. без данных` : ""}`;
  return <figure className="flex flex-col gap-2">
    <svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} role="img" aria-label={summary} className="h-40 w-full text-chart-1" preserveAspectRatio="none">
      <defs><pattern id="realtime-gap" width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><line x1="0" y1="0" x2="0" y2="6" stroke="currentColor" strokeWidth="2" className="text-text-secondary" /></pattern></defs>
      {minutes.map((minute, index) => {
        const x = index * barWidth + BAR_GAP / 2;
        if (minute.pageviews === null) return <rect key={minute.minute} x={x} y={0} width={barWidth - BAR_GAP} height={HEIGHT} fill="url(#realtime-gap)" opacity="0.5"><title>{`${time(minute.minute)}: ${GAP_LABEL}`}</title></rect>;
        const height = (minute.pageviews / top) * (HEIGHT - 4);
        return <rect key={minute.minute} x={x} y={HEIGHT - height} width={barWidth - BAR_GAP} height={height} fill="currentColor" />;
      })}
    </svg>
    <figcaption className="flex justify-between text-xs text-text-secondary">
      <span>{first === undefined ? null : time(first.minute)}</span><span>{last === undefined ? null : time(last.minute)}</span>
    </figcaption>
    <details className="text-sm">
      <summary className="min-h-11 cursor-pointer py-2">Таблица по минутам</summary>
      <table className="w-full border-collapse">
        <caption className="sr-only">Просмотры по минутам</caption>
        <thead><tr className="text-left text-text-secondary"><th scope="col" className="py-1 pr-4">Минута</th><th scope="col" className="py-1 text-right">Просмотры</th></tr></thead>
        <tbody>{minutes.map((minute) => <tr key={minute.minute} className="border-t border-border">
          <th scope="row" className="py-1 pr-4 text-left font-normal tabular-nums">{time(minute.minute)}</th>
          <td className="py-1 text-right tabular-nums">{minute.pageviews === null ? GAP_LABEL : minute.pageviews}</td>
        </tr>)}</tbody>
      </table>
    </details>
  </figure>;
}
