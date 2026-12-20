const timeFormat = new Intl.DateTimeFormat("en-US", { hour: "numeric", minute: "2-digit" });
const dateFormat = new Intl.DateTimeFormat("en-US", { weekday: "short", day: "numeric", month: "short" });

/** The dock's clock card, as the app writes it: "12:44" with "PM" after it, over "Tue, 8 Dec". */
function dockClock(now: Date) {
  const part = (type: Intl.DateTimeFormatPartTypes) =>
    dateFormat.formatToParts(now).find((p) => p.type === type)?.value ?? "";
  const time = timeFormat.formatToParts(now);
  return {
    time: time
      .filter((p) => p.type !== "dayPeriod")
      .map((p) => p.value)
      .join("")
      .trim(),
    marker: time.find((p) => p.type === "dayPeriod")?.value ?? "",
    date: `${part("weekday")}, ${part("day")} ${part("month")}`,
  };
}

let started = false;

/** Keeps every fake menu bar clock in step with the machine, ticking on the minute. */
export function initClock() {
  if (started) return;
  started = true;

  const update = () => {
    const now = new Date();
    document.querySelectorAll<HTMLElement>("[data-clock]").forEach((node) => {
      node.textContent = timeFormat.format(now);
    });
    document.querySelectorAll<HTMLElement>("[data-date]").forEach((node) => {
      node.textContent = dateFormat.format(now).replace(",", "");
    });
    const card = dockClock(now);
    document.querySelectorAll<HTMLElement>("[data-dock-time]").forEach((node) => {
      node.textContent = card.time;
    });
    document.querySelectorAll<HTMLElement>("[data-dock-marker]").forEach((node) => {
      node.textContent = card.marker;
    });
    document.querySelectorAll<HTMLElement>("[data-dock-date]").forEach((node) => {
      node.textContent = card.date;
    });
  };

  const tick = () => {
    update();
    window.setTimeout(tick, 60_000 - (Date.now() % 60_000) + 50);
  };
  tick();

  // Timers are throttled in background tabs: catch up the moment the tab is visible again.
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) update();
  });
}