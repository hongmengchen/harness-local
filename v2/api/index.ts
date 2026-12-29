// Generated from OpenAPI by harness-core. Keep positional IPC callers type-safe.
import * as client from './client'
export const operations = {
  "list": () => client.callList(),
  "register": (input: Parameters<typeof client.callRegister>[0]["input"]) => client.callRegister({ input }),
  "unregister": (input: Parameters<typeof client.callUnregister>[0]["input"]) => client.callUnregister({ input }),
  "validate": (input: Parameters<typeof client.callValidate>[0]["input"]) => client.callValidate({ input }),
  "start": (input: Parameters<typeof client.callStart>[0]["input"]) => client.callStart({ input }),
  "stop": (input: Parameters<typeof client.callStop>[0]["input"]) => client.callStop({ input }),
  "restart": (input: Parameters<typeof client.callRestart>[0]["input"]) => client.callRestart({ input }),
  "adopt": (input: Parameters<typeof client.callAdopt>[0]["input"]) => client.callAdopt({ input }),
  "stopPid": (input: Parameters<typeof client.callStopPid>[0]["input"]) => client.callStopPid({ input }),
  "logs": (input: Parameters<typeof client.callLogs>[0]["input"]) => client.callLogs({ input }),
  "openUrl": (input: Parameters<typeof client.callOpenUrl>[0]["input"]) => client.callOpenUrl({ input }),
  "openFolder": (input: Parameters<typeof client.callOpenFolder>[0]["input"]) => client.callOpenFolder({ input }),
  "mcpInfo": () => client.callMcpInfo(),
  "cleanupStale": () => client.callCleanupStale()
} as const

export type Method = keyof typeof operations
export type Args<M extends Method> = Parameters<(typeof operations)[M]>
export type Result<M extends Method> = Awaited<ReturnType<(typeof operations)[M]>>
export function invoke<M extends Method>(method: M, ...args: Args<M>): Promise<Result<M>> {
  if (!Object.hasOwn(operations, method)) throw Error('Invalid plugin method')
  const call = operations[method] as (...args: Args<M>) => Promise<Result<M>>
  return call(...args)
}
