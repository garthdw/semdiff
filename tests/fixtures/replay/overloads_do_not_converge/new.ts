
export interface PrintableFactory<P extends PrintableOptions<any> = PrintableOptions<any>> {
}
function isPrintableFactory<P extends PrintableOptions<any> = PrintableOptions<any>>(
): value is PrintableFactory<P> {
}
function flattenPages(pages: PaperPage[]): PaperPage[] {
  for (const page of pages) {
    if (Array.isArray(page)) {
    }
  }
}
export function make<TFactory extends PrintableFactory<any>>(
): BoundPaper<TFactory>
export function make<P>(type: Builder<P>, props?: P, ...pages: PaperPage[]): any {
  if (isPrintableFactory(type)) {
    return new Proxy(paper, {
      get(target, prop, receiver) {
        if (prop in target) {
          if (binding && binding.set) {
          }
        }
      },
    })
  }
  const getChapter = (id: string): Printable | undefined => {
  }
  const proxy = new Proxy(edition as any, {
    get(target, prop, receiver) {
      if (typeof prop === "string" && chapterMap[prop]) {
        if (author) {
        }
      }
    },
  })
}
export function publish(press: PrintContext, sheet: PaperPage): Printable {
  return wrapWithChapters(book, chapterMap)
}
export function assign(mapping: Record<string, string>, renderable: Printable): Printable
export function assign(mapping: any, paper: Paper<any> | Printable): Paper | Printable {
  if (paper instanceof Printable) {
  }
}
