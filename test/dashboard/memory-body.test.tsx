import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { Lexer } from "marked";
import React from "react";
import { MemoryBody } from "../../packages/dashboard/src/memory-body.js";
import { cleanup, render } from "./ui-fixture.js";

const allowedTags = new Set(
  "div span p h1 h2 h3 h4 h5 h6 blockquote hr br strong em del ol ul li code pre table thead tbody tr th td".split(
    " ",
  ),
);
const allowedClasses = new Set([
  "memory-body",
  "memory-literal",
  "memory-table",
  "memory-task",
  "memory-center",
  "memory-end",
]);

afterEach(() => {
  try {
    for (const element of document.body.querySelectorAll("*")) {
      assert.ok(allowedTags.has(element.localName), element.localName);
      for (const { name, value } of Array.from(element.attributes)) {
        if (element.localName === "ol" && name === "start") {
          assert.match(value, /^\d+$/u);
        } else {
          assert.equal(name, "class");
          assert.ok(allowedClasses.has(value), value);
        }
      }
    }
  } finally {
    cleanup();
  }
});

void test("Memory Markdown renders block and inline structure", () => {
  const text = [
    "### Heading",
    "",
    "> *one*",
    "> ~~two~~",
    "",
    "---",
    "",
    "1. outer",
    "   - [x] done",
    "   - [ ] pending",
    "",
    "| **name** | value |",
    "| :---: | ---: |",
    "| a | `b` |",
    "",
    "```js",
    "a < b",
    "```",
    "",
    "```",
    "**still code**",
    "# to the end",
  ].join("\n");
  const { container } = render(<MemoryBody text={text} />);
  const read = (selector: string) =>
    container.querySelector(selector)?.textContent;
  assert.equal(read("h3"), "Heading");
  assert.equal(read("blockquote > p > em"), "one");
  assert.equal(read("em + br + del"), "two");
  assert.ok(container.querySelector("hr"));
  assert.equal(read("ol > li > ul > li"), "☑ done");
  assert.equal(read("ol > li > ul > li + li"), "☐ pending");
  assert.equal(container.querySelector("input"), null);
  assert.equal(read(".memory-table > table thead th strong"), "name");
  assert.equal(read("tbody td code"), "b");
  assert.equal(read("pre > code"), "a < b");
  assert.equal(read("pre + pre > code"), "**still code**\n# to the end");
});

void test("Memory HTML, links and images remain selectable, inert text", () => {
  const block =
    '<script>alert(1)</script>\n<iframe src="https://example.org"></iframe>';
  const inline = 'inline <img src="x"> <a href="y">label</a>';
  const text = [
    block,
    inline,
    "[visit](javascript:alert(1)) ![photo](https://example.org/photo)",
    "<https://example.org/once>",
  ].join("\n\n");
  const { container } = render(<MemoryBody text={text} />);
  assert.ok(container.textContent.includes(block));
  assert.ok(container.textContent.includes(inline));
  assert.ok(
    container.textContent.includes(
      "visit (javascript:alert(1)) photo (https://example.org/photo)",
    ),
  );
  assert.equal(
    container.textContent.split("https://example.org/once").length,
    2,
  );
});

void test("Memory Markdown is lexed only when the body changes", (t) => {
  const lex = t.mock.method(Lexer, "lex");
  const { rerender } = render(<MemoryBody text="same" />);
  rerender(<MemoryBody text="same" />);
  assert.equal(lex.mock.callCount(), 1);
  rerender(<MemoryBody text="changed" />);
  assert.equal(lex.mock.callCount(), 2);
});

void test("Memory skips lexing oversized tables even inside quotes or indentation", (t) => {
  const lex = t.mock.method(Lexer, "lex");
  const table =
    "h|".repeat(240) + "\n" + "-|".repeat(240) + "\n" + "x\n".repeat(480);
  for (const prefix of ["", "> ", "  "]) {
    const text = table.replace(/^/gmu, prefix);
    const { container } = render(<MemoryBody text={text} />);
    assert.equal(container.querySelector("table"), null);
    assert.equal(container.querySelector(".memory-literal")?.textContent, text);
  }
  assert.equal(lex.mock.callCount(), 0);
});

void test("A short table in a long conversation stays formatted", () => {
  const text =
    "message\n".repeat(2500) +
    "\nh|h|h|h|h|h\n-|-|-|-|-|-\nx\n\n" +
    "reply\n".repeat(2500);
  const { container } = render(<MemoryBody text={text} />);
  assert.equal(container.querySelectorAll("tbody td").length, 6);
});

void test("Memory keeps reference links and images literal without repeating destinations", () => {
  const definition = "[x]: https://example.org/" + "a".repeat(1000);
  for (const reference of ["[x] ", "![alt][x] "]) {
    const text = reference.repeat(200) + "\n\n" + definition;
    const { container } = render(<MemoryBody text={text} />);
    assert.ok(container.textContent.length <= text.length);
    assert.ok(container.textContent.startsWith(reference.repeat(199)));
    assert.ok(container.textContent.endsWith(definition));
  }
});

void test("Memory preserves timestamps parsed as link definitions", () => {
  const text = "[12:34]: done\n[12:35]: completed";
  const { container } = render(<MemoryBody text={text} />);
  assert.equal(container.textContent, text);
  assert.equal(container.querySelectorAll("p").length, 2);
});

void test("Memory switches to literal text when an appended page exceeds the limit", (t) => {
  const lex = t.mock.method(Lexer, "lex");
  const text = "**a**" + "x".repeat(99_995);
  const { container, rerender } = render(<MemoryBody text={text} />);
  assert.equal(container.querySelector("strong")?.textContent, "a");
  rerender(<MemoryBody text={text + "y"} />);
  assert.equal(
    container.querySelector(".memory-literal")?.textContent,
    text + "y",
  );
  assert.equal(lex.mock.callCount(), 1);
});

void test("Memory retains non-default ordered list starts and multiline inline HTML", () => {
  const text = "7. A\n8. B\n\nbefore <!-- x\ny --> after\n\n1. first";
  const { container } = render(<MemoryBody text={text} />);
  const lists = container.querySelectorAll("ol");
  assert.equal(lists[0]?.getAttribute("start"), "7");
  assert.equal(lists[1]?.hasAttribute("start"), false);
  assert.equal(
    container.querySelector("p > span.memory-literal")?.textContent,
    "<!-- x\ny -->",
  );
});
