/**
 * Widens the tap target of a small native control (a 13 px checkbox or radio)
 * to about 44 px without changing how it looks: an invisible area around the
 * control that passes a tap on to it. It is not a second label, so the
 * control's accessible name stays what it was; the keyboard still uses the
 * control itself. Put it in a `relative` wrapper beside the control and give
 * the control `relative z-10`, so the control, not this area, takes a pointer
 * aimed at its centre.
 */
export const HIT_AREA_CONTROL_CLASS = "relative z-10";

export function HitArea({ controlId }: { readonly controlId: string }) {
  // `preventDefault`: inside a `<label>` the click would otherwise activate the control a second time.
  return <span aria-hidden="true" className="absolute -inset-4 cursor-pointer" onClick={(event) => { event.preventDefault(); event.stopPropagation(); document.getElementById(controlId)?.click(); }} />;
}
