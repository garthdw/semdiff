if (sale) {
  const rate = 0.5;
  discount(rate);
}
if (member) {
  if (total > 100) {
    const rate = 0.5;
    discount(rate);
    thank(member);
  }
}
