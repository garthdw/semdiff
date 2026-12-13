export const a = 1

declare global {
  interface Window {
    a: number
  }
}
