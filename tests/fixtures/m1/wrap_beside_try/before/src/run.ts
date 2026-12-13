export function run() {
  try {
    legacy();
  } finally {
    done();
  }
  first();
  second();
}
