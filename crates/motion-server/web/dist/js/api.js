// 所有对 /api/v1 的访问。只负责收发，不碰界面和状态。

export const API = "/api/v1";

async function getJSON(path) {
  const r = await fetch(API + path);
  if (!r.ok) throw new Error(`${r.status} ${path}`);
  return r.json();
}

const enc = encodeURIComponent;

export const fetchSession = () => getJSON("/auth/session");
export const fetchWall = () => getJSON("/wall");
export const fetchAgent = (id) => getJSON(`/agents/${enc(id)}`);
export const fetchMetrics = (id, sinceMs, maxPoints) =>
  getJSON(`/agents/${enc(id)}/metrics?since_ms=${Math.round(sinceMs)}&max_points=${maxPoints}`);

export const loginUrl = (returnTo) => `${API}/auth/login?return_to=${enc(returnTo)}`;
export const logout = () => fetch(`${API}/auth/logout`, { method: "POST" }).catch(() => {});

// 成功返回 null，失败返回错误信息
export async function removeAgent(id) {
  const r = await fetch(`${API}/agents/${enc(id)}`, { method: "DELETE" });
  if (r.ok) return null;
  return (await r.json().catch(() => null))?.error?.message ?? "移除失败";
}

// 实时推送。EventSource 断线后会自动重连，重连时服务端会先推一次完整快照。
export function openStream({ snapshot, agent, removed, error }) {
  const es = new EventSource(`${API}/stream`);
  es.addEventListener("snapshot", (e) => snapshot(JSON.parse(e.data)));
  es.addEventListener("agent", (e) => agent(JSON.parse(e.data)));
  es.addEventListener("removed", (e) => removed(JSON.parse(e.data).id));
  if (error) es.addEventListener("error", error);
  return es;
}
