/** `n` and its word, singular or plural ("1 call", "2 calls"). */
export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
