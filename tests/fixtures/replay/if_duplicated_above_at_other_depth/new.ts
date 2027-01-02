export function a(id) {
    if (id) {
      const found = find(id);
      if (!found) {
        throw new Error('missing');
      }
      config = found;
    }
  if (id) {
    const found = find(id);
    if (!found) {
      throw new Error('missing');
    }
    config = found;
  }
}
