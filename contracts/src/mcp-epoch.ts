import { z } from "zod";
import { MemoryDateSchema } from "./memory-types.js";

// JSON Schema has no minimum for a date-time string. RFC 3339 offsets are
// less than 24 hours, so only two local calendar dates need a clock comparison.
function epochBoundary(previousDay: boolean): string {
  const sign = previousDay ? "-" : "\\+";
  // The two fields are separated by at most ":59:59.999999999" in a valid time.
  const toOffset = `.{0,16}${sign}`;
  function pairs(
    max: number,
    separator: string,
    accepts: (difference: number) => boolean,
  ): string {
    const values = Array.from({ length: max + 1 }, (_, value) => value);
    const format = (value: number) =>
      String(value).padStart(String(max).length, "0");
    const alternatives = values.flatMap((local) => {
      const offsets = values.filter((offset) =>
        accepts(local - (previousDay ? max - offset : offset)),
      );
      if (!offsets.length) return [];
      // Group offsets by tens to keep the advertised tool schema small.
      const groups = Map.groupBy(offsets.map(format), (digits) =>
        digits.slice(0, -1),
      );
      const patterns = Array.from(groups, ([prefix, group]) => {
        const digits = group.map((value) => value.slice(-1)).join("");
        return prefix + (digits.length === 1 ? digits : `[${digits}]`);
      });
      const suffix =
        patterns.length === 1 ? patterns[0] : `(?:${patterns.join("|")})`;
      return [`${format(local)}${separator}${suffix}`];
    });
    return `(?:${alternatives.join("|")})`;
  }

  // On Jan 1 (+offset), local HH:MM must reach the offset. On Dec 31
  // (-offset), it must exceed 23:59 minus the offset. Compare hours, then
  // tens and units of minutes. Seconds never change the winning minute.
  const greater = (difference: number) => difference > 0;
  const equal = (difference: number) => difference === 0;
  const toMinute = `${toOffset}\\d\\d:`;
  const units = pairs(9, `${toMinute}\\d`, (difference) =>
    previousDay ? difference > 0 : difference >= 0,
  );
  const minutes = `(?:${pairs(5, toMinute, greater)}|(?=${pairs(5, toMinute, equal)})\\d${units})`;
  return `(?:${pairs(23, toOffset, greater)}|(?=${pairs(23, toOffset, equal)})\\d\\d:${minutes})`;
}

const atOrAfterEpoch = new RegExp(
  `^(?:(?:19(?:7[1-9]|[89]\\d)|[2-9]\\d{3})-|1970-(?!01-01T)|1970-01-01T(?:.{8,18}[Z-]|${epochBoundary(false)})|1969-12-31T${epochBoundary(true)})`,
  "u",
);

export const McpRecordedDateSchema = MemoryDateSchema.and(
  z.string().regex(atOrAfterEpoch),
);
