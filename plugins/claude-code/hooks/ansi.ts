export type Span = {
  text: string
  color?: string
  backgroundColor?: string
  bold?: boolean
  dimColor?: boolean
  italic?: boolean
  underline?: boolean
  inverse?: boolean
  strikethrough?: boolean
}

type Style = Omit<Span, 'text'>

const hex = (rgb: number[]) =>
  `#${rgb.map(part => part.toString(16).padStart(2, '0')).join('')}`

function applySgr(style: Style, codes: number[]): Style {
  let next = { ...style }

  for (let i = 0; i < codes.length; i++) {
    const code = codes[i]

    if ((code === 38 || code === 48) && codes[i + 1] === 2) {
      next[code === 38 ? 'color' : 'backgroundColor'] = hex(codes.slice(i + 2, i + 5))
      i += 4
    } else if (code === 0) next = {}
    else if (code === 1) next.bold = true
    else if (code === 2) next.dimColor = true
    else if (code === 3) next.italic = true
    else if (code === 4) next.underline = true
    else if (code === 7) next.inverse = true
    else if (code === 9) next.strikethrough = true
    else if (code === 22) {
      delete next.bold
      delete next.dimColor
    } else if (code === 23) delete next.italic
    else if (code === 24) delete next.underline
    else if (code === 27) delete next.inverse
    else if (code === 29) delete next.strikethrough
    else if (code === 39) delete next.color
    else if (code === 49) delete next.backgroundColor
  }

  return next
}

// A Text holding a control character is refused, which would blank the pane.
const printable = (text: string) =>
  text.replace(/\t/g, '    ').replace(/[\x00-\x1f\x7f-\x9f]/g, '')

export function parseAnsi(source: string): Span[][] {
  let style: Style = {}

  return source.split('\n').map(line => {
    const spans: Span[] = []

    // The capture group leaves each SGR's codes at the odd indexes.
    line.split(/\x1b\[([\d;]*)m/).forEach((part, index) => {
      if (index % 2 === 1) style = applySgr(style, part.split(';').map(Number))
      else if (printable(part) !== '') spans.push({ ...style, text: printable(part) })
    })

    return spans
  })
}

/** Splits a row after its marker and indentation, so that wrapped code can align with it. */
export function splitIndent(spans: Span[], maxIndent: number): [Span[], Span[]] {
  const row = spans.map(span => span.text).join('')
  let left = Math.min(row.match(/^\S? \s*/)?.[0].length ?? 0, maxIndent)
  const indent: Span[] = []
  const code: Span[] = []

  for (const span of spans) {
    const head = span.text.slice(0, left)
    const tail = span.text.slice(left)
    if (head) indent.push({ ...span, text: head })
    if (tail) code.push({ ...span, text: tail })
    left -= head.length
  }

  return [indent, code]
}
