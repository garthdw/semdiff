export function report(rows: string[], title = "report"): string {
  const header = title;
  const first = rows[0];
  const second = rows[1];
  const third = rows[2];
  const fourth = rows[3];
  const fifth = rows[4];
  const sixth = rows[5];
  const seventh = rows[6];
  const eighth = rows[7];
  const ninth = rows[8];
  const tenth = rows[9];
  return header + first + second + third + fourth + fifth + sixth + seventh + eighth + ninth + tenth + "!";
}
