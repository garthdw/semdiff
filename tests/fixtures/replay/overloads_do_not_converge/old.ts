export type PaperPage = Paper | Printable | null | undefined | false
export interface Paper<P = any> {
}
function isPrintableFactory(value: any): value is PrintableFactory<any> {
}
function ensureFlatAndSorted(pages: PaperPage[] | undefined): PaperPage[] {
  for (const page of pages) {
    if (Array.isArray(page)) {
      throw new TypeError("Paper pages must be flat. Spread nested lists with ...pages.")
    }
  }
}
export function make<P>(type: Section<P>, props?: P, pages?: PaperPage[]): Paper<P> {
}
export function publish(press: PrintContext, sheet: PaperPage): Printable {
}
export function Cover(props?: CoverOptions & { title?: any }, pages?: PaperPage[]): Paper<CoverOptions> {
}
export function authorOverride(authorId: string, paper: PaperPage): PaperPage {
  if (paper instanceof Printable) {
  }
}
