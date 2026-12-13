export function drain(queue: string[]): number {
  const total = queue.length;
  console.log("draining");
  queue.length = 0;
  return total;
}
