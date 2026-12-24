/** Where each note goes on the map: joined notes pull each other close, all push each other
 *  apart. The same notes give the same map every time. Answers x and y from 0 to 1. */
export function layout(count: number, links: [number, number][]): { x: number; y: number }[] {
  // a spiral to start from: even, and never two in one place
  const at = Array.from({ length: count }, (_, i) => ({ x: Math.sqrt(i + 0.5) * Math.cos(i * 2.39996), y: Math.sqrt(i + 0.5) * Math.sin(i * 2.39996) }));
  const rounds = Math.min(300, Math.round(6e6 / Math.max(1, count * count)) + 40);
  for (let r = 0; r < rounds; r++) {
    const heat = 0.6 * (1 - r / rounds) + 0.02;
    const move = at.map((p) => ({ x: -p.x * 0.06, y: -p.y * 0.06 }));
    for (let i = 0; i < count; i++) {
      for (let j = i + 1; j < count; j++) {
        const dx = at[i].x - at[j].x;
        const dy = at[i].y - at[j].y;
        const f = 1 / (dx * dx + dy * dy + 0.05);
        move[i].x += dx * f;
        move[i].y += dy * f;
        move[j].x -= dx * f;
        move[j].y -= dy * f;
      }
    }
    for (const [i, j] of links) {
      const dx = at[i].x - at[j].x;
      const dy = at[i].y - at[j].y;
      move[i].x -= dx * 0.5;
      move[i].y -= dy * 0.5;
      move[j].x += dx * 0.5;
      move[j].y += dy * 0.5;
    }
    at.forEach((p, i) => {
      const far = Math.hypot(move[i].x, move[i].y) || 1;
      const step = Math.min(far, heat * 2) / far;
      p.x += move[i].x * step;
      p.y += move[i].y * step;
    });
  }
  const fit = (k: 'x' | 'y') => {
    const all = at.map((p) => p[k]);
    const [lo, hi] = [Math.min(...all), Math.max(...all)];
    return (v: number) => (hi - lo < 1e-6 ? 0.5 : (v - lo) / (hi - lo));
  };
  const [fx, fy] = [fit('x'), fit('y')];
  return at.map((p) => ({ x: fx(p.x), y: fy(p.y) }));
}
