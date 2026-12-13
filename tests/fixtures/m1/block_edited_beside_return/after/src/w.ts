export function a(id) {
  if (id) {
    const found = find(id);
    if (!found) {
      return err('missing');
    }
    config = found;
  }
  return ok(config);
}
