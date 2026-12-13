export const base = { color: "red", size: 1, weight: "bold" };

export const merged = { ...base, color: "blue", size: 2 };

export const config = { mode: "dark", debug: false };

export function Chip({ kind }: Props) {
  return <i title={"First tip"} data-kind={'plain'} />;
}
