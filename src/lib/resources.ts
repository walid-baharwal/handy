export const MIB = 1024 * 1024;

export function wholeNumber(text: string, scale = 1, minimum = 0): number {
  const value = Number(text);
  if (
    !/^\d+$/.test(text) ||
    !Number.isSafeInteger(value) ||
    value < minimum ||
    !Number.isSafeInteger(value * scale)
  ) {
    throw new Error("Enter a whole number within the supported range.");
  }
  return value * scale;
}

export function formatBytes(value: number | null | undefined): string {
  if (value == null) return "Unavailable";
  if (value >= 1024 * MIB)
    return `${(value / (1024 * MIB)).toLocaleString(undefined, { maximumFractionDigits: 1 })} GiB`;
  if (value >= MIB)
    return `${(value / MIB).toLocaleString(undefined, { maximumFractionDigits: 1 })} MiB`;
  return `${value.toLocaleString()} B`;
}

export function bytesFromMiB(text: string, minimum = 0): number {
  const bytes = Number(text) * MIB;
  if (!/^\d+(?:\.\d+)?$/.test(text) || !Number.isSafeInteger(bytes) || bytes < minimum) {
    throw new Error("Enter a MiB amount that resolves to a whole number of bytes.");
  }
  return bytes;
}

export function formatCpu(value: number | null | undefined): string {
  return value == null ? "Unavailable" : `${value.toLocaleString()}m`;
}
