/** The health board's lines: each URL as written (it may hold `{{name}}` from the active
 *  environment; a note after it, from ` #`, left out), and the lines that are skipped, with why,
 *  so none is dropped without a word. */
export interface HealthRows {
  /** URLs to check, as written */
  urls: string[];
  skipped: { line: number; text: string; why: string }[];
}

/** Whether `url` (filled in) is one the board checks. */
export function isHttpUrl(url: string): boolean {
  return /^https?:\/\/\S+$/i.test(url.trim());
}

export function healthRows(text: string): HealthRows {
  const out: HealthRows = { urls: [], skipped: [] };
  text.split('\n').forEach((raw, i) => {
    const t = raw.trim();
    if (!t) return;
    // a note after the URL (`https://x/health  # prod`) is the user's own, not part of it
    const url = t.replace(/\s+#.*$/, '');
    const skip = (why: string) => out.skipped.push({ line: i + 1, text: t, why });
    // a line that starts with a variable is judged once it is filled in, when it is checked
    if (url.startsWith('{{') || isHttpUrl(url)) out.urls.push(url);
    else if (/^https?:\/\//i.test(url)) skip('a space inside the URL: write it as %20, or start a note after it with #');
    else skip(/^[a-z][a-z0-9+.-]*:\/\//i.test(url) ? 'only http:// and https:// are checked' : 'no http:// or https:// at the start');
  });
  return out;
}
