type SearchableSegment = {
  sourceText: string;
  translations: readonly { text: string }[];
};

/** Filter the supplied rows without changing their display order. */
export function filterHistory<T extends SearchableSegment>(
  rows: T[],
  query: string,
): T[] {
  const normalize = (text: string) => text.normalize("NFKC").toLowerCase();
  const search = normalize(query).trim();
  if (!search) return rows;
  const terms = search.split(/\s+/);
  return rows.filter(({ sourceText, translations }) => {
    const fields = [sourceText, ...translations.map(({ text }) => text)].map(
      normalize,
    );
    return terms.every((term) => fields.some((field) => field.includes(term)));
  });
}

/**
 * Apollo updates known segments by ID. Insert new IDs in capture order so a
 * delayed update to an older row cannot become the latest caption.
 */
export function insertRecentSegment<T extends { id: string }>(
  rows: T[],
  segment: T,
  limit: number,
): T[] {
  const id = BigInt(segment.id);
  const position = rows.findIndex((row) => BigInt(row.id) >= id);
  if (position >= 0 && rows[position].id === segment.id) return rows;
  if (position === 0 && rows.length >= limit) return rows;
  const index = position < 0 ? rows.length : position;
  return [...rows.slice(0, index), segment, ...rows.slice(index)].slice(-limit);
}
