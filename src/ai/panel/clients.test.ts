import { describe, expect, it } from 'vitest';
import { CAPABILITIES, CAPABILITY_ROWS, CLIENTS, RULES_FILE, skillHint, startHint } from './clients';

describe('what each client gets', () => {
  it('has every row for every client, and says what to do wherever it falls short', () => {
    for (const { id } of CLIENTS) {
      expect(CAPABILITIES[id].map((c) => c.row)).toEqual([...CAPABILITY_ROWS]);
      for (const c of CAPABILITIES[id]) {
        if (c.has === 'no') expect(c.instead, `${id}: ${c.row}`).toBeTruthy();
      }
    }
  });

  it('offers the start prompt only where the client takes MCP prompts as commands', () => {
    expect(startHint('claude-code').prompt).toBe('/mcp__conduit__start');
    expect(startHint('claude-desktop').prompt).toContain('start');
    for (const id of ['codex', 'cursor', 'antigravity', 'other'] as const) {
      expect(startHint(id).prompt).toBeNull();
      expect(startHint(id).say).toMatch(/briefing/);
    }
    expect(skillHint('skill-rollback')[0].how).toBe('/mcp__conduit__skill-rollback');
  });

  it('names the rules file each client reads, and none for Claude Desktop', () => {
    expect(RULES_FILE).toMatchObject({ 'claude-code': 'CLAUDE.md', codex: 'AGENTS.md', cursor: '.cursor/rules/conduit.mdc', antigravity: 'GEMINI.md', 'claude-desktop': null });
  });
});
