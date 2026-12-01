const FUZZY_SIMILARITY_FLOOR = 0.75;

const similarity = (a: string, b: string) =>
  1 - levenshteinDistance(a, b) / Math.max(a.length, b.length);

/**
 * Whether `document` matches every whitespace-separated term of `query`.
 * A term matches when it appears verbatim (case-insensitive) anywhere in
 * the document, or when it is within one typo per four letters of a
 * single word of it.
 *
 * @example matchesSearch("costco gas", "Costco Gas Station #42") // true
 * @example matchesSearch("cotsco", "Costco") // false — two edits on six letters
 */
export const matchesSearch = (query: string, document: string) => {
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!terms.length) return true;

  const text = document.toLowerCase();
  const words = text.split(/\W+/).filter(Boolean);

  return terms.every(
    (term) =>
      text.includes(term) ||
      words.some((word) => similarity(term, word) >= FUZZY_SIMILARITY_FLOOR),
  );
};

const levenshteinDistance = (a: string, b: string) => {
  const dp = Array.from({ length: a.length + 1 }, () => Array(b.length + 1).fill(0));

  for (let i = 0; i <= a.length; i++) dp[i][0] = i;
  for (let j = 0; j <= b.length; j++) dp[0][j] = j;

  for (let i = 1; i <= a.length; i++) {
    for (let j = 1; j <= b.length; j++) {
      if (a[i - 1] === b[j - 1]) {
        dp[i][j] = dp[i - 1][j - 1];
      } else {
        dp[i][j] = Math.min(dp[i - 1][j], dp[i][j - 1], dp[i - 1][j - 1]) + 1;
      }
    }
  }

  return dp[a.length][b.length];
};
