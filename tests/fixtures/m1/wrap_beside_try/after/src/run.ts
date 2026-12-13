export function run() {
  try {
    first();
    second();
  } catch (error) {
    report(error);
  }
}
