export function flow(a: boolean, b: boolean) {
  if (a) {
    start();
    record(a);
  }
  if (b) {
    finish();
  }
}
