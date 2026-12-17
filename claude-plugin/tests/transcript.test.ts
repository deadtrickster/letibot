import { describe, expect, test } from 'claude-code/testing'

import type { BoardFile, ConversationRow, Tail } from '../types'
import { callText, shownCalls, tailAfter, tailRows, toolSummary } from '../hooks/transcript'

const board = (conversation: ConversationRow[]): BoardFile => ({
  cwd: '/work',
  at: 1,
  transcript: { next: 12, rows: [] },
  conversation,
})

const start = (): Tail => ({ session: 's-live', name: 'pkg', entries: [], next: 0, error: null })

describe('transcript pane', () => {
  test('two refreshes over one board draw the same rows once', () => {
    const b = board([
      { kind: 'user', text: 'please check' },
      { kind: 'assistant', text: 'looking now' },
      { kind: 'tools', calls: 2, by: [{ name: 'read', n: 2 }], thinking: 0, live: true, items: [] },
    ])
    const first = tailAfter(start(), b)
    expect(first).not.toBe(null)
    const second = tailAfter(first!, b)
    expect(second?.entries).toEqual(first?.entries)
    expect(tailRows(second!.entries)).toEqual(tailRows(first!.entries))
    expect(tailRows(second!.entries).filter(r => r.kind === 'user').length).toBe(1)
    expect(tailRows(second!.entries).filter(r => r.kind === 'summary').length).toBe(1)
  })

  test('a tool run folds into one summary line with counts and thinking lines', () => {
    const run = {
      kind: 'tools' as const,
      calls: 6,
      by: [
        { name: 'bash', n: 4 },
        { name: 'read', n: 2 },
      ],
      thinking: 12,
      live: false,
    }
    expect(toolSummary(run)).toBe('▸ 6 tool calls (bash ×4, read ×2) · 12 thinking lines')
    const rows = tailRows([
      { kind: 'user', text: 'go' },
      run,
      { kind: 'assistant', text: 'done' },
    ])
    expect(rows.map(r => r.kind)).toEqual(['user', 'summary', 'assistant'])
    expect(rows[0]?.text).toBe('› go')
    expect(rows[1]?.text).toBe('▸ 6 tool calls (bash ×4, read ×2) · 12 thinking lines')
  })

  test('bash shows its command string, never raw JSON', () => {
    const run = {
      kind: 'tools' as const,
      calls: 4,
      by: [{ name: 'bash', n: 4 }],
      thinking: 0,
      live: true,
      items: [
        { name: 'bash', arg: "sed -n '1,120p' crates/tools/src/builtins/mod.rs | tail -5" },
        { name: 'bash', arg: "python3 - <<'PY' p='propose.py'" },
      ],
    }
    const lines = tailRows([run])
      .filter(r => r.kind === 'call')
      .map(r => r.text)
    expect(lines[0]).toBe("▸ bash sed -n '1,120p' crates/tools/src/builtins/mod.rs | tail -5")
    expect(lines[1]).toBe("▸ bash python3 - <<'PY' p='propose.py'")
    for (const line of lines) {
      expect(line).not.toContain('{"command"')
    }
    expect(callText({ name: 'read', arg: 'a.rs' })).toBe('▸ read a.rs')
  })

  test('user and assistant rows appear in order', () => {
    const entries: ConversationRow[] = [
      { kind: 'user', text: 'first' },
      { kind: 'assistant', text: 'answer one' },
      { kind: 'tools', calls: 1, by: [{ name: 'read', n: 1 }], thinking: 0, live: false },
      { kind: 'assistant', text: 'answer two' },
      { kind: 'user', text: 'second' },
      { kind: 'assistant', text: 'done' },
    ]
    const rows = tailRows(entries)
    expect(rows.map(r => [r.kind, r.text])).toEqual([
      ['user', '› first'],
      ['assistant', 'answer one'],
      ['summary', '▸ 1 tool call (read ×1)'],
      ['assistant', 'answer two'],
      ['user', '› second'],
      ['assistant', 'done'],
    ])
  })

  test('only the live tail expands its calls', () => {
    const old = {
      kind: 'tools' as const,
      calls: 1,
      by: [{ name: 'read', n: 1 }],
      thinking: 0,
      items: [{ name: 'read', arg: 'a.rs' }],
    }
    const live = { ...old, live: true }
    expect(shownCalls(old)).toEqual([])
    expect(shownCalls(live).length).toBe(1)
    const rows = tailRows([old, { kind: 'assistant', text: 'x' }, live])
    expect(rows.filter(r => r.kind === 'call').length).toBe(1)
  })
})
