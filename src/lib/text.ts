/** `n` and its word, singular or plural ("1 call", "2 calls"). */
export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** `n` as at least `w` digits, zero-padded (its sign dropped): the parts of a date and time. */
export const pad = (n: number, w = 2) => String(Math.abs(n)).padStart(w, '0');
