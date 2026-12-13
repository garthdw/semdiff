export function flow(a: boolean, b: boolean) {
  if (a) {
    start();
  }
  if (b) {
    record(a);
    finish();
  }
}
