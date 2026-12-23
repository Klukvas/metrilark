/** The API sends browser and OS family separated by a middle dot. */
export function sessionDeviceLabel(label: string): string {
  return label.split(" · ").map((part, index) => part.trim().toLowerCase() === "unknown"
    ? index === 0 ? "Браузер не определён" : "ОС не определена"
    : part).join(" · ");
}
