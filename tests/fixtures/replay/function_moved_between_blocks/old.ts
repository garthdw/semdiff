function setup(flag: boolean) {
  if (flag) {
    function helper() {
      return 1;
    }
  }
  while (flag) {
    run();
  }
}
