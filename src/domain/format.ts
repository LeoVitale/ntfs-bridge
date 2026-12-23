const UNITS = ["B", "KB", "MB", "GB", "TB"];

/** The program that shows files, judging by a path it can open. */
export const fileManager = (location: string) => (/^[A-Z]:/i.test(location) ? "Explorador de Arquivos" : "Finder");

/** Decimal units, as Finder and drive boxes use. */
export function formatBytes(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= 999.5 && unit < UNITS.length - 1) {
    value /= 1000;
    unit++;
  }
  const digits = unit < 2 || value >= 100 ? 0 : 1;
  return `${value.toLocaleString("pt-BR", { maximumFractionDigits: digits })} ${UNITS[unit]}`;
}

export function formatDate(ms: number, now = new Date()): string {
  if (!ms) return "";
  const date = new Date(ms);
  const time = date.toLocaleTimeString("pt-BR", { hour: "2-digit", minute: "2-digit" });
  const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  if (ms >= midnight && ms < midnight + 86_400_000) return `Hoje, ${time}`;
  if (ms >= midnight - 86_400_000 && ms < midnight) return `Ontem, ${time}`;
  return date.toLocaleDateString("pt-BR", { day: "2-digit", month: "short", year: "numeric" });
}

export function formatRemaining(seconds: number): string {
  if (!Number.isFinite(seconds)) return "";
  if (seconds < 5) return "quase pronto";
  if (seconds < 60) return `faltam ${Math.ceil(seconds / 5) * 5} s`;
  if (seconds < 3600) return `faltam ${Math.ceil(seconds / 60)} min`;
  return `faltam ${Math.floor(seconds / 3600)} h ${Math.round((seconds % 3600) / 60)} min`;
}

export function plural(n: number, one: string, many: string): string {
  return `${n.toLocaleString("pt-BR")} ${n === 1 ? one : many}`;
}
