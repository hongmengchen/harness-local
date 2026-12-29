// Generated from OpenAPI by harness-core. Never send plugin requests over HTTP.
const order: Record<string, readonly string[]> = {
  "/harness-local/list": [],
  "/harness-local/register": ["input"],
  "/harness-local/unregister": ["input"],
  "/harness-local/validate": ["input"],
  "/harness-local/start": ["input"],
  "/harness-local/stop": ["input"],
  "/harness-local/restart": ["input"],
  "/harness-local/adopt": ["input"],
  "/harness-local/stopPid": ["input"],
  "/harness-local/logs": ["input"],
  "/harness-local/openUrl": ["input"],
  "/harness-local/openFolder": ["input"],
  "/harness-local/mcpInfo": [],
  "/harness-local/cleanupStale": []
}

export function invokeIPC<T>(url: string, options: RequestInit): Promise<T> {
  if (!Object.hasOwn(order, url) || options.method !== 'POST') throw Error('Invalid plugin operation')
  const params: Record<string, unknown> = typeof options.body === 'string' ? JSON.parse(options.body) : {}
  const names = order[url]
  let length = names.length
  while (length && !Object.hasOwn(params, names[length - 1])) length--
  const args = names.slice(0, length).map(name => params[name] ?? null)
  const { desk } = window as Window & { desk?: { invoke(method: string, ...args: unknown[]): Promise<unknown> } }
  if (!desk) throw Error('请从桌面端打开此工具')
  return desk.invoke(url.slice(url.lastIndexOf('/') + 1), ...args) as Promise<T>
}
