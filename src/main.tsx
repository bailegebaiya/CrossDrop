import React, { useCallback, useEffect, useId, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { open } from '@tauri-apps/plugin-dialog';
import './style.css';

type Peer = {
  id: string;
  name: string;
  address: string;
  cert: string;
  public_key: string;
};

type Job = {
  id: string;
  peer: string;
  direction: string;
  status: string;
  done: number;
  total: number;
  error: string;
};

type Snapshot = {
  me: Peer;
  fingerprint: string;
  peers: Peer[];
  trusted: Peer[];
  jobs: Job[];
  download: string;
  discovery_enabled: boolean;
  discovery_error: string;
  fingerprints: Record<string, string>;
};

type Tab = 'transfer' | 'history' | 'settings';
type Pairing = { peer: Peer; fingerprint: string };
type Notice = { message: string; detail?: string };
type TransferItem = { index: number; name: string; directory: boolean };
type FileAction = 'open' | 'reveal';

const pages = {
  transfer: { title: '文件传输', description: '选择文件或文件夹，然后发送给同一局域网上的设备。', icon: '⇄' },
  history: { title: '传输记录', description: '传输记录保存在本机。中断的任务可在发送端继续。', icon: '◷' },
  settings: { title: '设备与安全', description: '首次传输前，请核对双方设备指纹并互相信任。', icon: '⚙' },
};

const statusLabels: Record<string, string> = {
  sending: '正在发送',
  receiving: '正在接收',
  hashing: '正在校验文件',
  verifying: '正在校验文件',
  paused: '已暂停',
  interrupted: '传输中断',
  complete: '已完成',
};

function parseNotice(fallback: string, error: unknown): Notice {
  const detail = error instanceof Error ? error.message : String(error);
  if (/^(权限|文件|设备|任务|无法|请先|不支持|路径|原文件|原位置|原发送|接收|发送|传输|已暂停|缺少|不能|拒绝|不安全|续传|非法|无效|消息|找不到|只能|这条|BLAKE3|Windows 保留)/u.test(detail)) {
    return { message: detail };
  }

  const translations: [RegExp, string][] = [
    [/no space left|disk full|os error (?:28|112)\b/i, '磁盘空间不足，请释放空间后重试。'],
    [/permission denied|access is denied|operation not permitted|os error (?:1|5|13)\b/i, '访问受限，请检查本机文件及文件夹权限。'],
    [/no such file|cannot find (?:the )?(?:file|path)|os error (?:2|3)\b/i, '找不到文件或文件夹，请确认它仍在原位置。'],
    [/certificate|unknownissuer|badcertificate/i, '无法验证对方证书，请重新核对设备指纹。'],
    [/timed out|timeout|deadline has elapsed/i, '操作超时，请确认对方设备在线后重试。'],
    [/connection reset|broken pipe|unexpected end|early eof|connection abort/i, '连接已中断，请确认双方在线后在发送端继续。'],
  ];
  return { message: translations.find(([pattern]) => pattern.test(detail))?.[1] ?? fallback, detail };
}

function displayName(name?: string) {
  if (name === 'macos 设备') return 'Mac 设备';
  if (name === 'windows 设备') return 'Windows 设备';
  return name || '本机设备';
}

function formatBytes(value: number) {
  const units = ['字节', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toLocaleString('zh-CN', { maximumFractionDigits: unit ? 1 : 0 })} ${units[unit]}`;
}

function isLive(job: Job) {
  return job.status === 'sending' || job.status === 'receiving' || job.status === 'hashing';
}

function isInterrupted(job: Job) {
  return job.status === 'paused' || job.status === 'interrupted';
}

function isTrusted(peer: Peer, trusted: Peer[]) {
  return trusted.some(saved =>
    saved.id === peer.id && saved.cert === peer.cert && saved.public_key === peer.public_key,
  );
}

function NoticeText({ notice }: { notice: Notice }) {
  return <>
    <span>{notice.message}</span>
    {notice.detail && <details>
      <summary>查看诊断详情</summary>
      <p>{notice.detail}</p>
    </details>}
  </>;
}

function TransferFileActions({ id, ready }: { id: string; ready: boolean }) {
  const listId = useId();
  const [items, setItems] = useState<TransferItem[]>();
  const [pickerAction, setPickerAction] = useState<FileAction>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<Notice>();
  const hasMultiple = Boolean(items && items.length > 1);

  async function openItem(action: FileAction, index?: number) {
    const reveal = action === 'reveal';
    setError(undefined);
    setPending(true);
    try {
      if (index === undefined) {
        const choices = items ?? await invoke<TransferItem[]>('transfer_items', { id });
        if (!choices.length) {
          throw new Error('无法找到此任务的文件或文件夹。');
        }
        setItems(choices);
        if (choices.length > 1) {
          setPickerAction(current => current === action ? undefined : action);
          return;
        }
        index = choices[0].index;
      }
      await invoke('open_transfer_item', { id, index, reveal });
    } catch (cause) {
      setError(parseNotice(
        reveal ? '无法打开文件位置，请确认文件仍在原位置。' : '无法打开项目，请确认文件仍在原位置。',
        cause,
      ));
    } finally {
      setPending(false);
    }
  }

  return <div className="job-files" aria-busy={pending}>
    <div className="job-file-actions">
      <button
        disabled={!ready || pending}
        aria-controls={hasMultiple ? listId : undefined}
        aria-expanded={hasMultiple ? pickerAction === 'open' : undefined}
        onClick={() => void openItem('open')}
      >直接打开</button>
      <button
        disabled={!ready || pending}
        aria-controls={hasMultiple ? listId : undefined}
        aria-expanded={hasMultiple ? pickerAction === 'reveal' : undefined}
        onClick={() => void openItem('reveal')}
      >打开文件位置</button>
    </div>
    {hasMultiple && <div id={listId} hidden={!pickerAction}>
      {pickerAction && <>
        <p className="job-file-hint">{pickerAction === 'reveal' ? '选择要定位的项目' : '选择要打开的项目'}</p>
        <ul className="job-file-list" aria-label="已传输的项目">
          {items?.map(item => <li key={item.index}>
            <div className="job-file-name">
              <span>{item.name}</span>
              {item.directory && <small>文件夹</small>}
            </div>
            <button
              aria-label={pickerAction === 'reveal' ? `定位 ${item.name}` : `打开 ${item.name}`}
              disabled={!ready || pending}
              onClick={() => void openItem(pickerAction, item.index)}
            >{pickerAction === 'reveal' ? '打开文件位置' : '直接打开'}</button>
          </li>)}
        </ul>
      </>}
    </div>}
    {error && <div className="job-error" role="alert"><NoticeText notice={error}/></div>}
  </div>;
}

function TrustDialog({
  pairing, currentFingerprint, onClose, onTrust,
}: {
  pairing: Pairing;
  currentFingerprint?: string;
  onClose: () => void;
  onTrust: () => Promise<void>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [confirmed, setConfirmed] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<Notice>();
  const changed = currentFingerprint !== pairing.fingerprint;

  useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);

  async function confirmTrust() {
    setSaving(true);
    setError(undefined);
    try {
      await onTrust();
    } catch (cause) {
      setError(parseNotice('无法保存设备信任，请重新核对指纹。', cause));
      setSaving(false);
    }
  }

  return <dialog
    ref={dialog}
    className="modal"
    aria-labelledby="trust-title"
    onCancel={event => {
      event.preventDefault();
      if (!saving) onClose();
    }}
  >
    <h2 id="trust-title">信任 {displayName(pairing.peer.name)}</h2>
    <p>请与对方「设备与安全」页面显示的完整指纹逐字核对。双方都需要信任对方。</p>
    <code>{pairing.fingerprint}</code>
    {changed && <p className="job-error" role="alert">设备已离线或指纹有变化，请关闭此窗口后重新核对。</p>}
    {error && <div className="error" role="alert"><NoticeText notice={error}/></div>}
    <label>
      <input
        type="checkbox"
        checked={confirmed}
        onChange={event => setConfirmed(event.target.checked)}
        disabled={saving || changed}
      />
      我已核对指纹，并允许此设备自动发送文件到本机。
    </label>
    <div className="buttons">
      <button autoFocus disabled={saving} onClick={onClose}>取消</button>
      <button
        className="primary"
        disabled={!confirmed || saving || changed}
        onClick={() => void confirmTrust()}
      >
        {saving ? '正在保存…' : '信任此设备'}
      </button>
    </div>
  </dialog>;
}

function App() {
  const desktop = isTauri();
  const [state, setState] = useState<Snapshot>();
  const [serviceError, setServiceError] = useState<Notice>();
  const [error, setError] = useState<Notice>();
  const [selected, setSelected] = useState('');
  const [paths, setPaths] = useState<string[]>([]);
  const [sending, setSending] = useState(false);
  const [choosing, setChoosing] = useState(false);
  const [changingDiscovery, setChangingDiscovery] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [tab, setTab] = useState<Tab>('transfer');
  const [pairing, setPairing] = useState<Pairing>();
  const [rates, setRates] = useState<Record<string, number>>({});
  const [pendingJobs, setPendingJobs] = useState<string[]>([]);
  const previous = useRef<{ time: number; jobs: Map<string, Job> } | undefined>(undefined);
  const refreshInFlight = useRef<Promise<void> | undefined>(undefined);

  const refresh = useCallback(async () => {
    if (refreshInFlight.current) return refreshInFlight.current;
    const request = (async () => {
      try {
        const next = await invoke<Snapshot>('snapshot');
        const now = performance.now();
        const last = previous.current;
        const currentRates: Record<string, number> = {};
        if (last && now > last.time) {
          const elapsed = (now - last.time) / 1000;
          for (const job of next.jobs) {
            const prior = last.jobs.get(job.id);
            if (prior && isLive(job)) {
              currentRates[job.id] = Math.max(0, (job.done - prior.done) / elapsed);
            }
          }
        }
        previous.current = { time: now, jobs: new Map(next.jobs.map(job => [job.id, job])) };
        setRates(currentRates);
        setState(next);
        setServiceError(undefined);
        if (!next.discovery_enabled) {
          setSelected('');
          setPairing(undefined);
        }
      } catch (cause) {
        setServiceError(parseNotice('无法读取传输状态。请重启 CrossDrop 后重试。', cause));
      }
    })();
    refreshInFlight.current = request;
    try {
      await request;
    } finally {
      refreshInFlight.current = undefined;
    }
  }, []);

  const addPaths = useCallback((newPaths: string[]) => {
    setPaths(current => [...new Set([...current, ...newPaths])]);
  }, []);

  useEffect(() => {
    if (!desktop) return;
    void refresh();
    const timer = window.setInterval(() => void refresh(), 1000);
    let disposed = false;
    let stopListening: (() => void) | undefined;
    void getCurrentWindow().onDragDropEvent(({ payload }) => {
      if (disposed) return;
      setDragging(payload.type === 'enter' || payload.type === 'over');
      if (payload.type === 'drop') {
        addPaths(payload.paths);
        setTab('transfer');
      }
    }).then(unlisten => {
      if (disposed) unlisten();
      else stopListening = unlisten;
    }).catch(cause => {
      if (!disposed) setError(parseNotice('拖放暂不可用。请使用「选择文件」或「选择文件夹」。', cause));
    });

    return () => {
      disposed = true;
      window.clearInterval(timer);
      stopListening?.();
    };
  }, [addPaths, desktop, refresh]);

  async function runAction(fallback: string, action: () => Promise<unknown>) {
    setError(undefined);
    try {
      await action();
      await refresh();
      return true;
    } catch (cause) {
      setError(parseNotice(fallback, cause));
      return false;
    }
  }

  async function choose(directory: boolean) {
    const selectionTitle = directory ? '选择要发送的文件夹' : '选择要发送的文件';
    setChoosing(true);
    try {
      setError(undefined);
      const result = await open({ title: selectionTitle, directory, multiple: true });
      if (result) addPaths(Array.isArray(result) ? result : [result]);
    } catch (cause) {
      setError(parseNotice(`无法打开${directory ? '文件夹' : '文件'}选择窗口。请通过拖放添加。`, cause));
    } finally {
      setChoosing(false);
    }
  }

  async function sendFiles() {
    const submittedPaths = new Set(paths);
    setSending(true);
    try {
      await runAction('无法开始发送。请检查所选文件和接收设备。', async () => {
        await invoke('send', { peerId: selected, paths });
        setPaths(current => current.filter(path => !submittedPaths.has(path)));
      });
    } finally {
      setSending(false);
    }
  }

  async function updateTask(job: Job, command: 'pause' | 'resume') {
    setPendingJobs(current => [...current, job.id]);
    try {
      await runAction(
        command === 'pause' ? '无法暂停任务，请刷新状态后重试。' : '无法继续传输，请检查对方设备和原文件。',
        () => invoke(command, { id: job.id }),
      );
    } finally {
      setPendingJobs(current => current.filter(id => id !== job.id));
    }
  }

  async function changeDiscovery(enabled: boolean) {
    setError(undefined);
    setChangingDiscovery(true);
    try {
      await invoke('set_discovery', { enabled });
    } catch (cause) {
      setError(parseNotice('无法更改附近设备发现设置，请重试。', cause));
    } finally {
      // The saved setting can change even if stopping the discovery service reports an error.
      await refreshInFlight.current;
      await refresh();
      setChangingDiscovery(false);
    }
  }

  const jobs = state?.jobs ?? [];
  const serviceReady = Boolean(state && !serviceError);
  const discoveryEnabled = state?.discovery_enabled ?? false;
  const discovering = serviceReady && discoveryEnabled && !state?.discovery_error;
  const peers = discovering ? state?.peers ?? [] : [];
  const trusted = state?.trusted ?? [];
  const target = peers.find(peer => peer.id === selected);
  const targetTrusted = target && isTrusted(target, trusted);
  const visibleJobs = tab === 'history' ? jobs : jobs.slice(0, 4);
  const discoveryStatus = !desktop ? '浏览器预览'
    : !serviceReady ? '局域网发现未就绪'
    : !discoveryEnabled ? '局域网发现已关闭'
    : discovering ? '局域网发现已开启'
    : '局域网发现不可用';
  const sendInstruction = sending ? '正在读取并校验所选文件…'
    : !serviceReady ? '正在等待桌面服务。'
    : !discoveryEnabled ? '开启附近设备发现后可选择接收设备。'
    : !discovering ? '暂时无法发现附近设备。'
    : !selected ? '请选择一台接收设备。'
    : !target ? '所选设备已离线，请选择其他设备。'
    : !targetTrusted ? '请先核对设备指纹并互相信任。'
    : !paths.length ? '请添加要发送的文件或文件夹。'
    : `接收设备：${displayName(target.name)}`;

  return <div className="shell">
    <aside>
      <div className="brand">
        <img className="logo" src={new URL('../src-tauri/icons/128x128.png?no-inline', import.meta.url).href} alt="" />
        CrossDrop
      </div>
      <nav aria-label="主导航">
        {(Object.keys(pages) as Tab[]).map(key => (
          <button
            key={key}
            aria-current={tab === key ? 'page' : undefined}
            className={tab === key ? 'active' : ''}
            onClick={() => setTab(key)}
          >
            <span aria-hidden="true">{pages[key].icon}</span>
            {pages[key].title}
          </button>
        ))}
      </nav>
      <div className="local">
        <span className={`dot ${discovering ? 'online' : ''}`} aria-hidden="true"/>
        <div>
          <strong>{displayName(state?.me.name)}</strong>
          <small>{discoveryStatus}</small>
        </div>
      </div>
    </aside>

    <main>
      <header>
        <h1>{pages[tab].title}</h1>
        <p>{pages[tab].description}</p>
      </header>
      {!desktop && <div className="notice">当前为界面预览。请使用桌面应用发现设备和发送文件。</div>}
      {serviceError && <div className="error" role="alert"><NoticeText notice={serviceError}/></div>}
      {state?.discovery_error && <div className="error" role="alert">
        <NoticeText notice={parseNotice('设备发现出现问题，请查看诊断详情。', state.discovery_error)}/>
      </div>}
      {error && <div className="error" role="alert">
        <button onClick={() => setError(undefined)}>关闭</button>
        <NoticeText notice={error}/>
      </div>}

      {tab === 'transfer' && <>
        <section className={`drop ${dragging ? 'drag' : ''}`} aria-labelledby="drop-title">
          <span className="drop-icon" aria-hidden="true">↥</span>
          <h2 id="drop-title">
            {paths.length ? `已添加 ${paths.length} 个项目` : '拖入文件或文件夹'}
          </h2>
          <div className="buttons">
            <button disabled={!serviceReady || choosing || sending} onClick={() => void choose(false)}>选择文件</button>
            <button disabled={!serviceReady || choosing || sending} onClick={() => void choose(true)}>选择文件夹</button>
          </div>
          {!!paths.length && <ul className="selection" aria-label="已添加的项目">
            {paths.map(path => {
              const name = path.split(/[\\/]/).filter(Boolean).at(-1) ?? path;
              return <li key={path} title={path}>
                <span>{name}</span>
                <button
                  aria-label={`移除 ${name}`}
                  disabled={sending}
                  onClick={() => setPaths(current => current.filter(item => item !== path))}
                >×</button>
              </li>;
            })}
          </ul>}
        </section>
        <section aria-labelledby="devices-title">
          <div className="section-title">
            <h2 id="devices-title">附近设备 {discovering && <small>{peers.length} 台</small>}</h2>
            <button
              className="discovery-switch"
              role="switch"
              aria-checked={discoveryEnabled}
              aria-label="附近设备发现"
              disabled={!serviceReady || changingDiscovery}
              onClick={() => void changeDiscovery(!discoveryEnabled)}
            >
              <span>设备发现</span>
              <span className="discovery-switch-track" aria-hidden="true"/>
            </button>
          </div>
          <div className="devices">
            {peers.map(peer => {
              const known = isTrusted(peer, trusted);
              const fingerprint = state?.fingerprints[peer.id];
              return <div className={`device ${selected === peer.id ? 'selected' : ''}`} key={peer.id}>
                <button
                  className="device-main"
                  aria-pressed={selected === peer.id}
                  onClick={() => setSelected(peer.id)}
                >
                  <span className="computer" aria-hidden="true">▱</span>
                  <span className="device-info">
                    <strong>{displayName(peer.name)}</strong>
                    <small>{peer.address} · {known ? '已信任' : '待核对指纹'}</small>
                  </span>
                  <span className="radio" aria-hidden="true">{selected === peer.id ? '●' : '○'}</span>
                </button>
                {!known && fingerprint && <button className="trust" onClick={() => {
                  setError(undefined);
                  setPairing({ peer, fingerprint });
                }}>核对并信任</button>}
              </div>;
            })}
            {!peers.length && <div className="empty">
              {serviceReady && !discoveryEnabled
                ? '设备发现已关闭。本机已停止搜索和广播，正在传输的任务可继续。'
                : discovering
                  ? '暂未发现设备。请在另一台电脑打开 CrossDrop，确认两台电脑连接同一局域网并允许本地网络访问。'
                  : '发现服务就绪后，附近的设备会出现在这里。'}
            </div>}
          </div>
          <div className="send-row">
            <span role="status">{sendInstruction}</span>
            <button
              className="primary"
              disabled={!serviceReady || !targetTrusted || !paths.length || sending || changingDiscovery}
              onClick={() => void sendFiles()}
            >{sending ? '准备中…' : '发送'}</button>
          </div>
        </section>
      </>}

      {tab === 'settings' && <section className="settings">
        <h2>本机指纹</h2>
        <p>首次配对时，请在对方电脑上核对这串指纹。</p>
        <code>{state?.fingerprint ?? '指纹将在桌面应用中显示'}</code>
        <h2>接收位置</h2>
        <p className="path">{state?.download ?? '下载文件夹中的 CrossDrop 目录'}</p>
        <h2>已信任设备</h2>
        <p>已信任的设备可以自动向本机发送文件。撤销信任会阻止它发起新传输。</p>
        {trusted.map(peer => <div className="trusted-row" key={peer.id}>
          <strong>{displayName(peer.name)}</strong>
          <button
            aria-label={`撤销对 ${displayName(peer.name)} 的信任`}
            onClick={() => void runAction('无法撤销设备信任，请重试。', () => invoke('forget', { id: peer.id }))}
          >撤销信任</button>
        </div>)}
        {!trusted.length && <p>暂无已信任的设备。</p>}
      </section>}

      {tab !== 'settings' && <section aria-labelledby="tasks-title">
        <div className="section-title">
          <h2 id="tasks-title">{tab === 'history' ? '所有任务' : '最近传输'}</h2>
        </div>
        {!jobs.length && <div className="empty">暂无传输记录。</div>}
        {visibleJobs.map(job => {
          const name = trusted.find(peer => peer.id === job.peer)?.name;
          const jobTitle = `${job.direction === 'send' ? '发送给' : '接收自'} ${name ? displayName(name) : '设备 ' + job.peer.slice(0, 8)}`;
          const percent = job.status === 'complete' ? 100
            : job.total ? Math.min(100, Math.floor(job.done / job.total * 100)) : 0;
          const pending = pendingJobs.includes(job.id);
          return <div className="job" key={job.id}>
            <div className="job-line">
              <span className="file-icon" aria-hidden="true">{job.direction === 'send' ? '↗' : '↙'}</span>
              <div className="job-info">
                <strong>{jobTitle}</strong>
                <small>
                  {statusLabels[job.status] ?? '状态未知'} · {formatBytes(job.done)} / {formatBytes(job.total)}
                  {rates[job.id] > 0 && ` · ${formatBytes(rates[job.id])}/秒`}
                </small>
              </div>
              <span>{percent}%</span>
              {(job.status === 'sending' || job.status === 'receiving') && <button
                disabled={pending || !serviceReady}
                onClick={() => void updateTask(job, 'pause')}
              >暂停</button>}
              {isInterrupted(job) && job.direction === 'send' && <button
                disabled={pending || !serviceReady}
                onClick={() => void updateTask(job, 'resume')}
              >继续传输</button>}
            </div>
            <progress aria-label={`${jobTitle}的传输进度`} value={percent} max={100}/>
            {job.status === 'complete' && <TransferFileActions id={job.id} ready={serviceReady}/>}
            {job.error && job.status !== 'paused' && <div className="job-error">
              <NoticeText notice={parseNotice('传输遇到问题，请检查设备连接和文件后重试。', job.error)}/>
            </div>}
            {isInterrupted(job) && job.direction === 'receive' && <small>请在发送设备上点击「继续传输」。</small>}
            {tab === 'history' && <small className="job-id">任务编号 {job.id}</small>}
          </div>;
        })}
        {tab === 'transfer' && jobs.length > visibleJobs.length &&
          <button onClick={() => setTab('history')}>查看全部传输记录</button>}
      </section>}
    </main>
    {pairing && <TrustDialog
      pairing={pairing}
      currentFingerprint={serviceReady ? state?.fingerprints[pairing.peer.id] : undefined}
      onClose={() => setPairing(undefined)}
      onTrust={async () => {
        await invoke('trust', { id: pairing.peer.id, fingerprint: pairing.fingerprint });
        setPairing(undefined);
        await refresh();
      }}
    />}
  </div>;
}

createRoot(document.getElementById('root')!).render(<React.StrictMode><App/></React.StrictMode>);
