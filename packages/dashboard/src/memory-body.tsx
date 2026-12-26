import { Lexer, type MarkedToken, type Token } from "marked";
import { Fragment, useMemo, type ReactNode } from "react";

const maxBodyLength = 100_000;
const maxTableCells = 20_000;

// The lexer pads even a one-character row to the full table width. Count
// dash runs in possible delimiter lines, including quoted and indented ones.
// Charge the header on the delimiter line, then assume the widest table
// seen so far continues until a blank line.
function exceedsTableLimit(text: string) {
  let width = 0;
  let cells = 0;
  for (const line of text.split(/\r\n?|\n/u)) {
    if (/^ *$/u.test(line)) width = 0;
    else if (/[:|]/u.test(line) && /^[ \t>:|-]+$/u.test(line)) {
      width = Math.max(width, line.match(/-+/gu)?.length ?? 0);
    }
    cells += width;
    if (cells > maxTableCells) return true;
  }
  return false;
}

export function MemoryBody({ text }: { text: string }) {
  const content = useMemo(() => {
    if (text.length <= maxBodyLength && !exceedsTableLimit(text)) {
      try {
        return renderTokens(Lexer.lex(text, { gfm: true, breaks: true }));
      } catch {
        // Deeply nested input can exhaust the lexer's call stack.
      }
    }
    return <div className="memory-literal">{text}</div>;
  }, [text]);
  return <div className="memory-body">{content}</div>;
}

function renderTokens(tokens: Token[]): ReactNode {
  // No lexer extensions. Narrow away Tokens.Generic at this boundary.
  return tokens.map((token, index) => (
    <Fragment key={index}>{renderToken(token as MarkedToken)}</Fragment>
  ));
}

const headings = ["h1", "h2", "h3", "h4", "h5", "h6"] as const;
const alignment = {
  left: undefined,
  center: "memory-center",
  right: "memory-end",
} as const;

// Keep URLs and raw HTML in text nodes. Only list numbers enter attributes.
function renderToken(token: MarkedToken): ReactNode {
  switch (token.type) {
    case "space":
      return null;
    case "def":
      return <p>{token.raw}</p>;
    case "paragraph":
      return <p>{renderTokens(token.tokens)}</p>;
    case "heading": {
      const Heading = headings[token.depth - 1]!;
      return <Heading>{renderTokens(token.tokens)}</Heading>;
    }
    case "blockquote":
      return <blockquote>{renderTokens(token.tokens)}</blockquote>;
    case "hr":
      return <hr />;
    case "br":
      return <br />;
    case "strong":
      return <strong>{renderTokens(token.tokens)}</strong>;
    case "em":
      return <em>{renderTokens(token.tokens)}</em>;
    case "del":
      return <del>{renderTokens(token.tokens)}</del>;
    case "list": {
      const items = renderTokens(token.items);
      if (!token.ordered) return <ul>{items}</ul>;
      const start =
        typeof token.start === "number" && token.start !== 1
          ? token.start
          : undefined;
      return <ol start={start}>{items}</ol>;
    }
    case "list_item":
      return (
        <li className={token.task ? "memory-task" : undefined}>
          {renderTokens(token.tokens)}
        </li>
      );
    case "checkbox":
      return token.checked ? "☑ " : "☐ ";
    case "codespan":
      return <code>{token.text}</code>;
    case "code":
      return (
        <pre>
          <code>{token.text}</code>
        </pre>
      );
    case "table":
      return (
        <div className="memory-table">
          <table>
            <thead>
              <tr>
                {token.header.map((cell, i) => (
                  <th key={i} className={alignment[cell.align ?? "left"]}>
                    {renderTokens(cell.tokens)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {token.rows.map((row, i) => (
                <tr key={i}>
                  {row.map((cell, j) => (
                    <td key={j} className={alignment[cell.align ?? "left"]}>
                      {renderTokens(cell.tokens)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    case "link":
    case "image":
      if (!token.raw.includes(token.href)) return token.raw;
      if (!token.text || token.text === token.href) return token.href;
      return (
        <>
          {renderTokens(token.tokens)} ({token.href})
        </>
      );
    case "text":
      return token.tokens ? renderTokens(token.tokens) : token.text;
    case "escape":
      return token.text;
    case "html":
      return token.block ? (
        <div className="memory-literal">{token.raw}</div>
      ) : (
        <span className="memory-literal">{token.raw}</span>
      );
    default:
      return (token as Token).raw;
  }
}
