<script setup>
// 一栏文件列表：后退 / 上一级 / 刷新 / 新建文件夹、地址栏（可直接输入路径）、常用位置下拉、按列排序、勾选
import { ref, reactive, computed, onMounted, onBeforeUnmount, nextTick } from 'vue';
import { NButton, NInput, NScrollbar, NCheckbox, NTooltip } from 'naive-ui';
import { FT, invoke, toast, ICON_DIR, ICON_FILE, PLACE_ICON, fmtSize, fmtDate, typeOf, prompt } from './ft';

const props = defineProps({ remote: Boolean, sendLabel: String, sendDisabled: Boolean });
const emit = defineEmits(['send', 'sel']);

// 状态对象对外暴露（父组件里的发送、刷新、自测都用它），字段与旧页面的 Pane 一致
const P = reactive({ remote: props.remote, path: null, parent: null, sep: '/', entries: [], sel: new Set(), hist: [], sort: 'name', desc: false, ready: !props.remote, loading: false });
const pathText = ref('');
const shownPath = () => (P.path === '' ? '此电脑' : P.path || '');

P.join = (name) => (P.path === '' ? name : P.path.endsWith(P.sep) ? P.path + name : P.path + P.sep + name);
P.load = async (path, push = true) => {
  if (P.loading) return;
  P.loading = true;
  try {
    const r = await invoke('ft_ls', { id: FT.id, remote: props.remote, path: path == null ? null : path });
    if (push && P.path != null && P.path !== r.path) P.hist.push(P.path);
    Object.assign(P, { path: r.path, parent: r.parent, sep: r.sep || '/', entries: r.entries || [] });
    P.sel.clear();
    pathText.value = shownPath();
    emit('sel');
  } catch (e) {
    toast((props.remote ? '远端：' : '本机：') + e, 4500);
    pathText.value = shownPath();
  } finally { P.loading = false; }
};
P.reload = () => (P.path == null ? P.load(null, false) : P.load(P.path, false));
P.selected = () => P.entries.filter((it) => P.sel.has(it.name));
P.render = () => emit('sel');

const sorted = computed(() => {
  const k = P.sort, d = P.desc ? -1 : 1;
  const val = (it) => (k === 'size' ? it.size || 0 : k === 'mtime' ? it.mtime || 0 : k === 'type' ? typeOf(it) : it.name.toLowerCase());
  return [...P.entries].sort((a, b) => (a.dir !== b.dir ? (a.dir ? -1 : 1) : (val(a) < val(b) ? -d : val(a) > val(b) ? d : a.name.localeCompare(b.name))));
});
const toggle = (it, on) => { on ? P.sel.add(it.name) : P.sel.delete(it.name); emit('sel'); };
const sortBy = (k) => { if (P.sort === k) P.desc = !P.desc; else { P.sort = k; P.desc = false; } };
const back = () => { const p = P.hist.pop(); if (p != null) P.load(p, false); };
function pathKey(e) {
  if (e.key === 'Enter') { const v = pathText.value.trim(); P.load(v === '此电脑' ? '' : v); e.target.blur(); }
  if (e.key === 'Escape') { pathText.value = shownPath(); e.target.blur(); }
}
async function mkdir() {
  const name = ((await prompt('新文件夹的名字')) || '').trim();
  if (!name) return;
  try { await invoke('ft_mkdir', { id: FT.id, remote: props.remote, dir: P.path, name }); P.reload(); } catch (e) { toast(String(e), 4500); }
}

// 地址栏右边的下拉：常用位置（此电脑、各个盘、桌面、文档……），最下面是当前所在的位置
const menu = ref(false);
let places = null;
const placeList = ref([]);
async function openMenu() {
  if (menu.value) { menu.value = false; return; }
  window.dispatchEvent(new Event('sd-close-places'));
  if (!places) {
    try { places = await invoke('ft_places', { id: FT.id, remote: props.remote }); } catch (e) { places = []; }
    if (!Array.isArray(places)) places = [];
  }
  placeList.value = places;
  menu.value = true;
}
const go = (path, checked) => { menu.value = false; if (!checked) P.load(path); };
const closeMenu = () => (menu.value = false);
const onKey = (e) => { if (e.key === 'Escape') menu.value = false; };
onMounted(() => { document.addEventListener('click', closeMenu); window.addEventListener('sd-close-places', closeMenu); document.addEventListener('keydown', onKey); });
onBeforeUnmount(() => { document.removeEventListener('click', closeMenu); window.removeEventListener('sd-close-places', closeMenu); document.removeEventListener('keydown', onKey); });
const dirIcon = ICON_DIR.replace('class="ico" ', '');

defineExpose({ P });
</script>

<template>
  <div class="pane">
    <div class="phead" :class="{ r: remote }">
      <span class="title">{{ remote ? FT.remoteName : FT.localName }}</span>
      <span class="tag" :class="{ r: remote }">{{ remote ? '远端' : '本机' }}</span>
      <span class="grow"></span>
      <span class="cnt">{{ P.sel.size ? `选中 ${P.sel.size} 项` : '' }}</span>
      <n-button type="primary" size="small" class="send" :disabled="sendDisabled" @click="emit('send')">{{ sendLabel }}</n-button>
    </div>
    <div class="box">
      <div class="bar">
        <n-button quaternary size="small" class="ib" title="后退" :disabled="!P.hist.length" @click="back"><svg viewBox="0 0 24 24"><path d="M15 5l-7 7 7 7"/></svg></n-button>
        <n-button quaternary size="small" class="ib" title="上一级" :disabled="P.parent == null" @click="P.parent != null && P.load(P.parent)"><svg viewBox="0 0 24 24"><path d="M5 15l7-7 7 7"/></svg></n-button>
        <n-button quaternary size="small" class="ib" title="刷新" @click="P.reload()"><svg viewBox="0 0 24 24"><path d="M20 12a8 8 0 1 1-2.6-5.9M20 4v5h-5"/></svg></n-button>
        <n-button quaternary size="small" class="ib" title="新建文件夹" :disabled="P.path === '' || P.path == null" @click="mkdir"><svg viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM12 11v5M9.5 13.5h5"/></svg></n-button>
        <div class="addr">
          <input v-model="pathText" class="path" spellcheck="false" autocapitalize="off" title="可以直接输入路径后按回车" @keydown="pathKey">
          <button class="drop" title="常用位置" @click.stop="openMenu"><svg viewBox="0 0 24 24"><path d="M7 9.5l5-5 5 5M7 14.5l5 5 5-5"/></svg></button>
        </div>
      </div>
      <div class="cols">
        <span></span>
        <span v-for="c in [['name', '名称'], ['mtime', '修改日期'], ['type', '类型'], ['size', '大小']]" :key="c[0]" :class="{ on: P.sort === c[0], desc: P.desc, num: c[0] === 'size' }" @click="sortBy(c[0])">{{ c[1] }}</span>
      </div>
      <n-scrollbar class="list">
        <div v-for="it in sorted" :key="it.name" class="rowf" :class="{ sel: P.sel.has(it.name), hid: it.hidden }" @click="toggle(it, !P.sel.has(it.name))" @dblclick="it.dir && P.load(P.join(it.name))">
          <span class="ck" @click.stop><n-checkbox size="small" :checked="P.sel.has(it.name)" @update:checked="(v) => toggle(it, v)" /></span>
          <span class="nm" :title="it.name"><span class="icw" v-html="it.dir ? ICON_DIR : ICON_FILE"></span><b>{{ it.name }}</b></span>
          <span class="dim">{{ fmtDate(it.mtime) }}</span>
          <span class="dim">{{ typeOf(it) }}</span>
          <span class="num">{{ it.dir ? '--' : fmtSize(it.size) }}</span>
        </div>
        <div v-if="!P.entries.length && P.path != null" class="empty">这里是空的</div>
      </n-scrollbar>
      <slot name="mask" />
    </div>
    <div v-if="menu" class="places" @click.stop>
      <div v-for="p in placeList" :key="p.path" class="it" :title="p.path === '' ? p.name : p.path" @click="go(p.path, false)"><span class="ckm"></span><span class="pi" v-html="PLACE_ICON[p.kind] || dirIcon"></span><b>{{ p.name }}</b></div>
      <template v-if="placeList.length"><hr><div class="cap">位置</div></template>
      <div v-if="P.path != null" class="it" :title="P.path === '' ? '此电脑' : P.path" @click="go(P.path, true)"><span class="ckm">✓</span><span class="pi" v-html="P.path === '' ? PLACE_ICON.computer : dirIcon"></span><b>{{ P.path === '' ? '此电脑' : P.path }}</b></div>
    </div>
  </div>
</template>

<style scoped>
.pane{min-width:0;min-height:0;display:flex;flex-direction:column;gap:6px;position:relative}
.phead{display:flex;align-items:center;gap:8px;height:32px}
.phead.r{flex-direction:row-reverse}
.title{font-size:16px;font-weight:650;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.tag{flex:none;font-size:11.5px;padding:1px 8px;border-radius:5px;background:var(--line);color:var(--muted)}
.tag.r{background:rgba(163,41,49,.18);color:#E0777C}
.cnt{color:var(--muted);font-size:12px;white-space:nowrap}
.box{flex:1;min-height:0;background:var(--card);border:1px solid var(--line);border-radius:10px;display:flex;flex-direction:column;overflow:hidden;position:relative}
.bar{display:flex;gap:4px;padding:7px;border-bottom:1px solid var(--line);align-items:center}
.ib{width:30px;padding:0}
.ib svg{width:15px;height:15px;stroke:currentColor;fill:none;stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round}
.addr{flex:1;min-width:0;display:flex;position:relative;margin-left:4px}
.path{flex:1;min-width:0;height:28px;font:inherit;color:inherit;background:var(--input);border:1px solid var(--line);border-radius:7px;padding:0 30px 0 9px;user-select:text;-webkit-user-select:text;outline:none}
.path:focus{border-color:var(--brand);box-shadow:0 0 0 2px rgba(163,41,49,.2)}
.drop{position:absolute;right:3px;top:3px;width:22px;height:22px;border:0;border-radius:5px;background:var(--brand);color:#fff;padding:0;cursor:pointer;display:grid;place-items:center}
.drop:hover{filter:brightness(1.1)}
.drop svg{width:12px;height:12px;stroke:currentColor;fill:none;stroke-width:2.4;stroke-linecap:round;stroke-linejoin:round}
.cols,.rowf{display:grid;grid-template-columns:30px minmax(0,1fr) 122px 56px 74px;align-items:center}
.cols{border-bottom:1px solid var(--line);color:var(--muted);font-size:12px;height:26px;flex:none}
.cols span{padding:0 6px;cursor:pointer;white-space:nowrap}
.cols span:hover{color:var(--fg)}
.cols span.num{text-align:right}
.cols span.on::after{content:" ↑"}.cols span.on.desc::after{content:" ↓"}
.list{flex:1;min-height:0}
.rowf{height:28px}
.rowf:nth-child(even){background:var(--row2)}
.rowf:hover{background:var(--hover)}
.rowf.sel{background:rgba(163,41,49,.18)}
.rowf>span{padding:0 6px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.ck{display:flex;justify-content:center}
.nm{display:flex;align-items:center;gap:6px;padding-left:2px}
.nm b{font-weight:400;overflow:hidden;text-overflow:ellipsis}
.icw{display:flex;flex:none}
.icw :deep(.ico){width:16px;height:16px}
.num{text-align:right;color:var(--muted);font-variant-numeric:tabular-nums}
.dim{color:var(--muted);font-size:12px;font-variant-numeric:tabular-nums}
.rowf.hid{opacity:.55}
.empty{padding:26px 12px;text-align:center;color:var(--muted)}
.places{position:absolute;right:8px;top:80px;z-index:20;min-width:230px;max-width:calc(100% - 16px);max-height:min(70vh,460px);overflow-y:auto;background:var(--card2);border:1px solid var(--line);border-radius:10px;box-shadow:0 10px 30px rgba(0,0,0,.45);padding:5px}
.places .it{display:flex;align-items:center;gap:9px;padding:5px 10px 5px 8px;border-radius:6px;white-space:nowrap;cursor:default}
.places .it:hover{background:var(--brand);color:#fff}
.places .it b{font-weight:400;overflow:hidden;text-overflow:ellipsis}
.ckm{width:12px;flex:none;text-align:center}
.pi{display:flex;flex:none}
.pi :deep(svg){width:17px;height:17px}
.places hr{border:0;border-top:1px solid var(--line);margin:5px 4px}
.cap{padding:2px 10px 3px 30px;color:var(--muted);font-size:11.5px}
</style>
