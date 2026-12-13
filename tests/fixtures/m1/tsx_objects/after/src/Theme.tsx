export const base = { weight: "bold", color: "red", size: 1 };

export const merged = { color: "blue", ...base, size: 2 };

export const config = { mode: "dark", debug: false };

export function Chip({ kind }: Props) {
  return <i title={"Second tip"} data-kind={'plain'} />;
}
