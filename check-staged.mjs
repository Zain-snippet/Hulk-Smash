import { execFileSync } from 'node:child_process'
import { pathToFileURL } from 'node:url'

export function flagged(path) {
  const name = path.split('/').at(-1).toLowerCase()
  return (name !== '.env.example' && /^\.env(?:\.|$)/.test(name)) ||
    /\.(?:pem|pfx|p12|key|exe|dll|msi|cab|pdb|log|ndjson|dmp)$/.test(name) ||
    /^(?:id_rsa|id_ed25519|id_ecdsa)$/.test(name)
}

export function staged(cwd) {
  const paths = execFileSync('git', [
    'diff', '--cached', '--no-renames', '--name-only', '--diff-filter=d', '-z'
  ], { cwd, encoding: 'utf8' })
  return paths.split('\0').filter(flagged)
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const hits = staged(process.cwd())
  for (const path of hits) console.error('Review staged file', JSON.stringify(path))
  if (hits.length) process.exitCode = 1
  else console.log('No flagged staged paths.')
}
