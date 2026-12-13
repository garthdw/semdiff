import { a } from 'a'

export const b = a

declare module '#app' {
  interface PageMeta {
    title?: string
  }
}
