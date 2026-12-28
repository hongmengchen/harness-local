'use strict';

(() => {
  const root = document.getElementById('app')
  const state = {
    data: { envs: [], summary: { envCount: 0, runningServices: 0, totalServices: 0 } },
    busy: false,
    notice: null,
    inputPath: '',
    logModal: null,
    mcpModal: null,
  }

  const KIND_LABELS = { frontend: '前端', backend: '后端', db: '数据库', worker: '任务', other: '服务' }
  const TARGET_LABELS = { local: '本地', canary: '灰度', staging: '预发', prod: '线上', remote: '远端' }
  const STATE_LABELS = {
    running: '运行中',
    workspace: '本区运行',
    starting: '启动中',
    unhealthy: '不健康',
    crashed: '已崩溃',
    orphaned: '端口残留',
    external: '外部占用',
    partial: '部分运行',
    issue: '待处理',
    error: '配置异常',
    stopped: '已停止',
  }

  function shortHost(url) {
    if (!url) return ''
    try {
      const u = new URL(url)
      return u.host
    } catch {
      return url
    }
  }

  function el(tag, attrs, ...children) {
    const node = document.createElement(tag)
    if (tag === 'button') node.type = 'button'
    for (const [key, value] of Object.entries(attrs || {})) {
      if (value == null || value === false) continue
      if (key === 'class') node.className = value
      else if (key.startsWith('on')) node.addEventListener(key.slice(2).toLowerCase(), value)
      else if (['disabled', 'checked'].includes(key)) node[key] = !!value
      else node.setAttribute(key, value === true ? '' : String(value))
    }
    for (const child of children.flat()) {
      if (child == null || child === false) continue
      node.append(typeof child === 'string' ? document.createTextNode(child) : child)
    }
    return node
  }

  async function invoke(method, payload) {
    if (!window.desk || typeof window.desk.invoke !== 'function') {
      throw new Error('未检测到 Harness Desk 宿主环境')
    }
    return payload === undefined ? window.desk.invoke(method) : window.desk.invoke(method, payload)
  }

  function setNotice(kind, text) {
    state.notice = text ? { kind, text } : null
    render()
  }

  async function refresh(silent = false) {
    if (!silent) { state.busy = true; render() }
    try {
      state.data = await invoke('list')
    } catch (err) {
      if (!silent) setNotice('error', String(err?.message || err))
    } finally {
      state.busy = false
      render()
    }
  }

  async function runAction(label, method, payload) {
    state.busy = true
    setNotice(null, '')
    try {
      const res = await invoke(method, payload)
      await refresh(true)
      const warnings = Array.isArray(res?.warnings) ? res.warnings.filter(Boolean) : []
      if (warnings.length) {
        setNotice('warn', label + '完成，提示：' + warnings.join('；'))
      } else {
        setNotice('ok', label + '完成')
      }
    } catch (err) {
      setNotice('error', label + '失败：' + String(err?.message || err))
    } finally {
      state.busy = false
      render()
    }
  }

  async function stopExternalProcess(label, pid) {
    if (!pid) return
    if (!window.confirm(`确认停止外部进程 ${label}（PID ${pid}）及其子进程？`)) return
    await runAction(`停止进程 PID ${pid}`, 'stopPid', { pid })
  }

  async function registerEnv() {
    const trimmed = state.inputPath.trim()
    if (!trimmed) {
      setNotice('error', '请输入 hd.yaml / hd.json 路径或包含它的项目目录')
      return
    }
    await runAction('登记环境', 'register', { configPath: trimmed })
    if (state.notice?.kind === 'ok') {
      state.inputPath = ''
      render()
    }
  }

  async function openLogs(env, svc) {
    state.logModal = { env, svc, logs: '正在读取日志…', loading: true }
    render()
    try {
      const res = await invoke('logs', { id: env.id, service: svc.name, tail: 300 })
      state.logModal = { env, svc, logs: res?.logs || '暂无日志输出。', loading: false }
    } catch (err) {
      state.logModal = { env, svc, logs: '读取日志失败：' + String(err?.message || err), loading: false }
    }
    render()
  }

  async function openMcpInfo() {
    try {
      state.mcpModal = await invoke('mcpInfo')
    } catch (err) {
      setNotice('error', '获取 MCP 配置失败：' + String(err?.message || err))
    }
    render()
  }

  function renderEnvCard(env) {
    const allRunning = env.totalCount > 0 && env.runningCount === env.totalCount
    const headerParts = [`${STATE_LABELS[env.state] || env.state} · ${env.runningCount}/${env.totalCount}`]
    if ((env.workspaceCount || 0) > 0) headerParts.push(`${env.workspaceCount} 本区`)
    if ((env.externalCount || 0) > 0) headerParts.push(`${env.externalCount} 外部`)
    const headerSummary = headerParts.join(' · ')
    const bgProcs = env.backgroundProcesses || []
    return el('div', { class: 'env-card', key: env.id },
      el('div', { class: 'env-head' },
        el('div', { class: 'env-title' },
          el('span', { class: 'dot ' + env.state, 'aria-hidden': 'true' }),
          el('strong', null, env.name),
          el('span', { class: 'wt-tag' }, env.worktree || '主工作区'),
          el('span', { class: 'svc-state ' + env.state }, headerSummary),
          el('span', { class: 'env-path', title: env.workspaceDir }, env.workspaceDir)
        ),
        el('div', { class: 'env-controls' },
          allRunning
            ? el('button', { class: 'btn sm danger', disabled: state.busy, onClick: () => runAction(`停止 ${env.name}`, 'stop', { id: env.id }) }, '全部停止')
            : el('button', { class: 'btn sm primary', disabled: state.busy, onClick: () => runAction(`启动 ${env.name}`, 'start', { id: env.id, newPort: (env.externalCount || 0) > 0 }) }, '全部启动'),
          el('button', { class: 'btn sm', onClick: () => invoke('openFolder', { path: env.workspaceDir, target: 'files' }).catch(e => setNotice('error', String(e))) }, '目录'),
          el('button', { class: 'btn sm', onClick: () => invoke('openFolder', { path: env.workspaceDir, target: 'terminal' }).catch(e => setNotice('error', String(e))) }, '终端'),
          el('button', { class: 'btn ghost sm', disabled: state.busy, title: '停止并移除登记', onClick: () => runAction(`移除 ${env.name}`, 'unregister', { id: env.id, stop: true }) }, '移除')
        )
      ),
      env.configError && el('div', { class: 'notice error', style: 'margin: 10px 14px;' }, env.configError),
      el('div', { class: 'service-list' },
        (env.services || []).map(svc => {
          const isWorkspace = svc.state === 'workspace'
          const isExternal = svc.state === 'external' || svc.state === 'orphaned'
          const occupied = isWorkspace || isExternal
          const active = svc.state === 'running' || svc.state === 'starting' || svc.state === 'unhealthy'
          const targetKey = svc.target ? String(svc.target).toLowerCase() : ''
          const targetLabel = targetKey ? (TARGET_LABELS[targetKey] || svc.target) : ''
          const extTip = [
            svc.externalPid ? `PID ${svc.externalPid}` : '',
            svc.externalName || '',
            svc.externalCwd ? `目录：${svc.externalCwd}` : '',
            svc.externalCmd ? `命令：${svc.externalCmd}` : '',
            svc.upstream ? `上游：${svc.upstream}` : '',
          ].filter(Boolean).join('\n')
          return el('div', { class: 'service-row' },
            el('div', { class: 'svc-name' },
              el('span', { class: 'dot ' + svc.state, 'aria-hidden': 'true' }),
              el('strong', { title: svc.cmd }, svc.name),
              occupied && svc.externalPid && el('span', { class: 'pid-tag', title: extTip }, `PID ${svc.externalPid}`),
              !occupied && svc.pid && el('span', { class: 'pid-tag', title: svc.adopted ? `已纳管 PID ${svc.pid}` : `托管进程 PID ${svc.pid}` }, `PID ${svc.pid}`),
              targetLabel && el('span', {
                class: 'target-tag ' + (TARGET_LABELS[targetKey] ? targetKey : 'remote'),
                title: svc.upstream ? `上游：${svc.upstream}` : `环境：${targetLabel}`,
              }, targetLabel)
            ),
            el('span', { class: 'kind-tag' }, KIND_LABELS[svc.kind] || svc.kind),
            el('span', { class: 'svc-state ' + svc.state, title: extTip || undefined }, STATE_LABELS[svc.state] || svc.state),
            el('div', { class: 'svc-endpoint' },
              svc.port != null && el('span', null, ':' + svc.port),
              svc.url && el('button', {
                class: 'link-btn',
                title: '在浏览器打开 ' + svc.url,
                onClick: () => invoke('openUrl', { url: svc.url }).catch(e => setNotice('error', String(e))),
              }, svc.url),
              svc.upstream && el('span', { class: 'upstream-hint', title: `上游：${svc.upstream}` }, `→ ${shortHost(svc.upstream)}`),
              svc.occupiedBy && el('span', { class: 'ext-cmd' }, `端口正由 ${svc.occupiedBy} 使用`),
              occupied && svc.externalCmd && el('span', { class: 'ext-cmd', title: extTip }, svc.externalCmd)
            ),
            el('div', { class: 'svc-actions' },
              active
                ? el('button', { class: 'btn sm danger', disabled: state.busy, onClick: () => runAction(`停止 ${svc.name}`, 'stop', { id: env.id, service: svc.name }) }, '停止')
                : svc.occupiedBy
                  ? el('button', {
                      class: 'btn sm',
                      disabled: state.busy,
                      title: `默认端口 :${svc.port} 正由 ${svc.occupiedBy} 使用，点击换端口启动`,
                      onClick: () => runAction(`换端口启动 ${svc.name}`, 'start', { id: env.id, service: svc.name, newPort: true }),
                    }, '换端口启动')
                : isWorkspace
                  ? el('button', {
                      class: 'btn sm primary',
                      disabled: state.busy,
                      title: `将本工作区已运行的 PID ${svc.externalPid || ''} 纳管为受控服务`,
                      onClick: () => runAction(`纳管 ${svc.name}`, 'adopt', { id: env.id, service: svc.name, pid: svc.externalPid, port: svc.port }),
                    }, '纳管')
                  : isExternal
                    ? el('button', {
                        class: 'btn sm primary',
                        disabled: state.busy,
                        title: `端口 :${svc.port} 已被外部占用，点击自动分配空闲端口启动`,
                        onClick: () => runAction(`换端口启动 ${svc.name}`, 'start', { id: env.id, service: svc.name, newPort: true }),
                      }, '换端口启动')
                    : el('button', { class: 'btn sm', disabled: state.busy, onClick: () => runAction(`启动 ${svc.name}`, 'start', { id: env.id, service: svc.name }) }, '启动'),
              occupied && svc.externalPid && el('button', {
                class: 'btn ghost sm danger',
                disabled: state.busy,
                title: `停止进程 PID ${svc.externalPid}`,
                onClick: () => stopExternalProcess(svc.name, svc.externalPid),
              }, isWorkspace ? '停止' : '停外部'),
              isWorkspace && el('button', {
                class: 'btn ghost sm',
                disabled: state.busy,
                title: `另起一个空闲端口启动 ${svc.name}`,
                onClick: () => runAction(`换端口启动 ${svc.name}`, 'start', { id: env.id, service: svc.name, newPort: true }),
              }, '换端口'),
              el('button', { class: 'btn ghost sm', disabled: state.busy, onClick: () => runAction(`重启 ${svc.name}`, 'restart', { id: env.id, service: svc.name }) }, '重启'),
              el('button', { class: 'btn ghost sm', onClick: () => openLogs(env, svc) }, '日志')
            )
          )
        })
      ),
      bgProcs.length > 0 && el('div', { class: 'bg-section' },
        el('div', { class: 'bg-heading' }, `工作区后台进程 · ${bgProcs.length}`),
        bgProcs.map(proc => el('div', { class: 'bg-row' },
          el('div', { class: 'svc-name' },
            el('span', { class: 'dot external', 'aria-hidden': 'true' }),
            el('strong', null, proc.name || 'process'),
            el('span', { class: 'pid-tag' }, `PID ${proc.pid}`)
          ),
          el('div', { class: 'bg-detail' },
            (proc.ports || []).length > 0 && el('span', { class: 'bg-ports' }, (proc.ports || []).map(p => ':' + p).join(' ')),
            proc.url && el('button', {
              class: 'link-btn',
              title: '在浏览器打开 ' + proc.url,
              onClick: () => invoke('openUrl', { url: proc.url }).catch(e => setNotice('error', String(e))),
            }, proc.url),
            proc.cmd && el('span', { class: 'ext-cmd', title: [proc.cwd ? `目录：${proc.cwd}` : '', proc.cmd].filter(Boolean).join('\n') }, proc.cmd)
          ),
          el('button', {
            class: 'btn ghost sm danger',
            disabled: state.busy,
            onClick: () => stopExternalProcess(proc.name || 'process', proc.pid),
          }, '停止')
        ))
      )
    )
  }

  function render() {
    root.innerHTML = ''
    const { envs = [], summary = {} } = state.data || {}
    const groups = new Map()
    for (const env of envs) {
      const key = env.repo || env.name
      if (!groups.has(key)) groups.set(key, [])
      groups.get(key).push(env)
    }

    const inputEl = el('input', {
      type: 'text',
      placeholder: '输入项目或 worktree 目录，或 hd.yaml / hd.json 路径（如 C:\\projects\\my-app）',
      value: state.inputPath,
      onInput: e => { state.inputPath = e.target.value },
      onKeydown: e => { if (e.key === 'Enter') registerEnv() },
    })

    const shell = el('div', { class: 'shell' },
      el('div', { class: 'topbar' },
        el('div', { class: 'title-group' },
          el('h1', null, '本地环境'),
          el('span', { class: 'summary-pill' }, `${summary.envCount || 0} 个工作区`),
          el('span', { class: 'summary-pill ' + ((summary.runningServices || 0) > 0 ? 'ok' : '') },
            `${summary.runningServices || 0} / ${summary.totalServices || 0} 运行中`),
          (summary.workspaceServices || 0) > 0 && el('span', { class: 'summary-pill teal' },
            `${summary.workspaceServices} 本区运行`),
          (summary.externalServices || 0) > 0 && el('span', { class: 'summary-pill warn' },
            `${summary.externalServices} 外部占用`),
          (summary.backgroundProcesses || 0) > 0 && el('span', { class: 'summary-pill' },
            `${summary.backgroundProcesses} 后台进程`)
        ),
        el('div', { class: 'actions' },
          el('button', { class: 'btn', disabled: state.busy, onClick: () => runAction('清理过期租约', 'cleanupStale') }, '清理过期'),
          el('button', { class: 'btn', onClick: openMcpInfo }, 'MCP 配置'),
          el('button', { class: 'btn', disabled: state.busy, onClick: () => refresh(false) }, '刷新')
        )
      ),
      el('div', { class: 'register-bar' },
        inputEl,
        el('button', { class: 'btn primary', disabled: state.busy, onClick: registerEnv }, '登记工作区')
      ),
      state.notice && el('div', { class: 'notice ' + state.notice.kind, role: 'status' }, state.notice.text),
      el('div', { class: 'scroll' },
        !envs.length
          ? el('div', { class: 'empty' },
              el('h2', null, '尚未登记本地开发环境'),
              el('p', null, '在项目根目录放入 hd.yaml 后输入路径登记，或让 Agent 通过 MCP 调用 env_register 自动登记。登记后可统一查看前/后端/数据库状态、一键启停与打开验证。'),
              el('button', { class: 'btn primary', onClick: openMcpInfo }, '查看 MCP 接入配置')
            )
          : [...groups.entries()].map(([repo, items]) => el('section', { class: 'repo-group' },
              el('div', { class: 'repo-heading' }, repo, el('span', null, `· ${items.length}`)),
              items.map(renderEnvCard)
            ))
      )
    )

    root.append(shell)

    if (state.logModal) {
      const { env, svc, logs } = state.logModal
      root.append(el('div', { class: 'drawer-backdrop', onClick: e => { if (e.target === e.currentTarget) { state.logModal = null; render() } } },
        el('div', { class: 'drawer', role: 'dialog', 'aria-modal': 'true', 'aria-label': '服务日志' },
          el('div', { class: 'drawer-head' },
            el('strong', null, `${env.name} / ${svc.name} · 日志（已脱敏）`),
            el('div', { class: 'actions' },
              el('button', { class: 'btn sm', onClick: () => openLogs(env, svc) }, '刷新'),
              el('button', { class: 'btn sm', onClick: () => { state.logModal = null; render() } }, '关闭')
            )
          ),
          el('div', { class: 'drawer-body' }, el('pre', null, logs))
        )
      ))
    }

    if (state.mcpModal) {
      const info = state.mcpModal
      root.append(el('div', { class: 'drawer-backdrop', onClick: e => { if (e.target === e.currentTarget) { state.mcpModal = null; render() } } },
        el('div', { class: 'drawer', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'MCP 接入配置' },
          el('div', { class: 'drawer-head' },
            el('strong', null, '本地 MCP Server 接入配置'),
            el('button', { class: 'btn sm', onClick: () => { state.mcpModal = null; render() } }, '关闭')
          ),
          el('div', { class: 'drawer-body' },
            el('pre', null, info.configJson)
          ),
          el('div', { class: 'drawer-foot' },
            el('span', null, '账本目录：' + info.dataDir),
            el('button', {
              class: 'btn sm primary',
              onClick: async () => {
                try {
                  await navigator.clipboard.writeText(info.configJson)
                  setNotice('ok', '已复制 MCP 配置 JSON')
                  state.mcpModal = null
                  render()
                } catch {
                  setNotice('error', '复制失败，请手动选中复制')
                }
              },
            }, '复制配置')
          )
        )
      ))
    }
  }

  render()
  refresh(false)
  setInterval(() => {
    if (!state.busy && !state.logModal && !state.mcpModal) refresh(true)
  }, 5000)
})()
