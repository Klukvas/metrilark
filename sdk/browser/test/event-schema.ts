import { readFileSync } from 'node:fs';
type Rule = Readonly<{
  type?: string; const?: unknown; minimum?: number; maximum?: number; minLength?: number; maxLength?: number; pattern?: string; format?: string;
  required?: readonly string[]; additionalProperties?: unknown; properties?: Readonly<Record<string, Rule | false>>;
  dependentRequired?: Readonly<Record<string, readonly string[]>>; dependentSchemas?: Readonly<Record<string, Rule>>;
}>;
const contracts = new URL('../../../docs/contracts/', import.meta.url);
export const readContract = (path: string): unknown => JSON.parse(readFileSync(new URL(path, contracts), 'utf8'));
const schema = readContract('event.schema.json') as Rule;
const hasType = (type: string, value: unknown): boolean =>
  type === 'integer' ? Number.isInteger(value) : type === 'object' ? typeof value === 'object' && value !== null && !Array.isArray(value) : typeof value === type;
/** The keywords event.schema.json uses for the fields of a report; nested values of other fields are not checked. */
function violations(rule: Rule, value: unknown, path: string): readonly string[] {
  if (rule.type && !hasType(rule.type, value)) return [`${path}: type`];
  if ('const' in rule && value !== rule.const) return [`${path}: const`];
  if (typeof value === 'number') return value < (rule.minimum ?? -Infinity) || value > (rule.maximum ?? Infinity) ? [`${path}: range`] : [];
  if (typeof value === 'string') {
    const isValid = value.length >= (rule.minLength ?? 0) && value.length <= (rule.maxLength ?? Infinity) && (!rule.pattern || new RegExp(rule.pattern, 'u').test(value))
      && (rule.format !== 'date-time' || Number.isFinite(Date.parse(value)));
    return isValid ? [] : [`${path}: string`];
  }
  if (typeof value !== 'object' || value === null) return [];
  const fields = value as Readonly<Record<string, unknown>>;
  const missing = [...(rule.required ?? []), ...Object.entries(rule.dependentRequired ?? {}).flatMap(([name, others]) => name in fields ? others : [])].filter(name => !(name in fields));
  return [
    ...missing.map(name => `${path}/${name}: required`),
    ...Object.entries(fields).flatMap(([name, field]) => {
      const nested = rule.properties?.[name];
      if (nested === false || nested === undefined && rule.additionalProperties === false) return [`${path}/${name}: forbidden`];
      return nested ? violations(nested, field, `${path}/${name}`) : [];
    }),
    ...Object.entries(rule.dependentSchemas ?? {}).flatMap(([name, dependent]) => name in fields ? violations(dependent, value, path) : []),
  ];
}
export const eventViolations = (event: unknown): readonly string[] => violations(schema, event, '');
