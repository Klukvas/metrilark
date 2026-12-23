import { Fragment } from "react";

import { DataText } from "@/components/data/data-text";

/**
 * An identifier such as an event name (`[A-Za-z0-9_.:-]`, QA 4-02): in a
 * narrow column it wraps after «_», «.» or «:», never inside a word —
 * `legacy_click` may become «legacy_ / click», not «legacy_c / lick». Any
 * other string keeps `DataText`, which may wrap anywhere and shows hidden
 * characters.
 */

const IDENTIFIER = /^[A-Za-z0-9_.:-]+$/;
const AFTER_SEPARATOR = /(?<=[_.:])/;

export function IdentifierText({ value }: { readonly value: string }) {
  if (!IDENTIFIER.test(value)) return <DataText value={value} className="[overflow-wrap:anywhere]" />;
  return <bdi className="[overflow-wrap:normal]">{value.split(AFTER_SEPARATOR).map((part, index) => <Fragment key={index}>{index === 0 ? null : <wbr />}{part}</Fragment>)}</bdi>;
}
