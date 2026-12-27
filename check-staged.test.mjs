import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, writeFileSync, renameSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { flagged, staged } from './check-staged.mjs'

test('allows source and example templates', () => {
  for (const path of ['src/lib.rs', 'docs/.env.example', 'README.md', 'x.envoy'])
    assert.equal(flagged(path), false, path)
})

test('flags private or binary names', () => {
  for (const path of ['.ENV', 'config/.env.local', 'x.PFX', 'id_ed25519', 'a b.MSI', 'app.dmp', 'trace.ndjson'])
    assert.equal(flagged(path), true, path)
})

test('checks rename destinations and ignores deletions and unstaged files', t => {
  const cwd = mkdtempSync(join(tmpdir(), 'staging-test-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const git = (...args) => execFileSync('git', args, { cwd })
  git('init', '-q')
  for (const name of ['old.log', 'sample.txt']) writeFileSync(join(cwd, name), name)
  git('add', '-f', 'old.log', 'sample.txt')
  git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture')
  git('rm', '-q', 'old.log')
  renameSync(join(cwd, 'sample.txt'), join(cwd, 'new file.KEY'))
  git('add', '-Af', '.')
  writeFileSync(join(cwd, '.env'), '')
  assert.deepEqual(staged(cwd), ['new file.KEY'])
})
