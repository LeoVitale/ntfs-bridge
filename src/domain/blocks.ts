export type Block = "used" | "incoming" | "free";

/**
 * The drive drawn as memory blocks. Anything stored lights at least one
 * block, and a drive that is not full always keeps one free.
 */
export function driveBlocks(count: number, total: number, used: number, incoming = 0): Block[] {
  if (total <= 0) return Array(count).fill("free");
  const fit = (bytes: number) => {
    if (bytes <= 0) return 0;
    if (bytes >= total) return count;
    return Math.min(count - 1, Math.max(1, Math.round((bytes / total) * count)));
  };
  const usedBlocks = fit(used);
  const end = incoming > 0 ? Math.min(count, Math.max(usedBlocks + 1, fit(used + incoming))) : usedBlocks;
  return Array.from({ length: count }, (_, i) =>
    i < usedBlocks ? "used" : i < end ? "incoming" : "free",
  );
}
