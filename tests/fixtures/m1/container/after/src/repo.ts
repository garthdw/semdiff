export class Repo extends Base {
  find(id: string): string {
    return id.trim();
  }

  list(): string[] {
    return [];
  }
}
