<script setup>
// 概览：近 N 天的事件 / 错误 / 事故 / 会话数，会话成功率、走中继的比例，每日趋势（纯 CSS 小柱图）。
import { computed, watch } from 'vue';
import { NSpin } from 'naive-ui';
import { fmtBytes } from '@/common/fmt';
import SvgIcon from '../SvgIcon.vue';
import { useRpc, arr, obj, num, pct, dur, isNum, srcName } from './util';

const props = defineProps({ days: { type: Number, default: 3 }, tick: { type: Number, default: 0 }, item: { type: String, default: '' } });
const emit = defineEmits(['open', 'close']);
const { data, err, busy, done, run } = useRpc(null);
const load = () => run({ type: 'tele-overview', days: props.days });
watch(() => [props.days, props.tick], load, { immediate: true });

const o = computed(() => obj(data.value));
const totals = computed(() => obj(o.value.totals));
const sess = computed(() => obj(o.value.sessions));
const builds = computed(() => obj(o.value.builds));
const store = computed(() => obj(o.value.store));
const okRate = computed(() => (isNum(sess.value.total) && isNum(sess.value.failed) ? pct(sess.value.total - sess.value.failed, sess.value.total) : null));
const relayRate = computed(() => pct(sess.value.relay, sess.value.total));
// 每日趋势：三张小柱图共用一行日期。柱高按各自的最大值算，至少留一条细线表示“这天有”
const daily = computed(() => arr(o.value.daily).filter((d) => d && typeof d === 'object'));
const CHARTS = [['events', '事件', ''], ['errors', '错误', 'bad'], ['incidents', '事故', 'warn']];
const maxOf = (k) => Math.max(1, ...daily.value.map((d) => (isNum(d[k]) ? d[k] : 0)));
const hOf = (d, k, max) => { const v = isNum(d[k]) ? d[k] : 0; return v <= 0 ? 0 : Math.max(4, Math.round((v / max) * 100)); };
const dayLabel = (s) => String(s || '').replace(/^\d{4}-/, '');
// 各来源的事件数：{来源: 数量}（数量也可能是 {events, errors} 这样的对象）
const bySrc = computed(() => {
  const rows = Object.entries(obj(o.value.bySrc)).map(([k, v]) => ({ k, n: isNum(v) ? v : isNum(obj(v).events) ? v.events : 0, e: isNum(obj(v).errors) ? v.errors : null }));
  const max = Math.max(1, ...rows.map((r) => r.n));
  return rows.sort((a, b) => b.n - a.n).map((r) => ({ ...r, w: Math.max(2, Math.round((r.n / max) * 100)) }));
});
</script>

<template>
  <div>
    <div v-if="err" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">概览没查出来：{{ err }}</div></div>
    <div v-else-if="!done" class="dg-busy"><n-spin size="small" />正在统计…</div>
    <template v-else>
      <div class="dg-grid dg-tiles" :style="busy ? 'opacity:.6' : ''">
        <div class="dg-tile"><span>事件</span><b>{{ num(totals.events) }}</b><small>近 {{ days }} 天各端上报的记录</small></div>
        <div class="dg-tile"><span>错误</span><b :class="{ bad: totals.errors > 0 }">{{ num(totals.errors) }}</b><small>error 级事件</small></div>
        <div class="dg-tile"><span>事故</span><b :class="{ bad: totals.incidents > 0 }">{{ num(totals.incidents) }}</b><small>出事时整包上传的现场</small></div>
        <div class="dg-tile"><span>远控会话</span><b>{{ num(totals.sessions) }}</b><small>平均时长 {{ sess.avgDur ? dur(sess.avgDur) : '—' }}</small></div>
        <button type="button" class="dg-tile" title="去看问题列表" @click="emit('open', 'issues')"><span>未解决的问题</span><b :class="o.issuesOpen > 0 ? 'bad' : 'ok'">{{ num(o.issuesOpen) }}</b><small>同类错误归并后的条数 →</small></button>
      </div>

      <div class="dg-grid dg-two dg-sec">
        <section class="panel">
          <div class="panel-h"><svg-icon name="devices" :size="18" /><h2>会话质量</h2></div>
          <div v-if="!sess.total" class="muted">这段时间没有远控会话。</div>
          <template v-else>
            <div class="ov-meter">
              <div class="ov-meter-h"><span>成功率</span><b class="num">{{ okRate == null ? '—' : okRate + '%' }}</b></div>
              <div class="ov-track"><i class="ok" :style="{ width: (okRate || 0) + '%' }"></i></div>
              <small>{{ num(sess.total) }} 场里有 {{ num(sess.failed) }} 场出过问题（没连上、中途出错或上传过事故）</small>
            </div>
            <div class="ov-meter">
              <div class="ov-meter-h"><span>走中继的比例</span><b class="num">{{ relayRate == null ? '—' : relayRate + '%' }}</b></div>
              <div class="ov-track"><i class="gold" :style="{ width: (relayRate || 0) + '%' }"></i></div>
              <small>{{ num(sess.relay) }} 场经服务器中继，其余直连或没有记到通路</small>
            </div>
            <button type="button" class="tlink" @click="emit('open', 'sessions')">看会话列表 →</button>
          </template>
        </section>
        <section class="panel">
          <div class="panel-h"><svg-icon name="layers" :size="18" /><h2>来源与版本</h2></div>
          <div v-if="bySrc.length" class="ov-src">
            <div v-for="r in bySrc" :key="r.k">
              <span class="ell">{{ srcName(r.k) }}</span>
              <div class="ov-track"><i :style="{ width: r.w + '%' }"></i></div>
              <b class="num">{{ num(r.n) }}</b>
            </div>
          </div>
          <div v-else class="muted">这段时间没有事件。</div>
          <dl class="dg-kv" style="margin-top:16px">
            <div><dt>网页构建号</dt><dd class="mono sel-text">{{ builds.web || '—' }}</dd></div>
            <div><dt>服务器构建号</dt><dd class="mono sel-text">{{ builds.server || '—' }}</dd></div>
            <div><dt>最新客户端</dt><dd class="mono sel-text">{{ builds.latest || '—' }}</dd></div>
            <div v-if="isNum(store.bytes)"><dt>记录占用</dt><dd>{{ fmtBytes(store.bytes) }}<template v-if="isNum(store.maxBytes)"> / {{ fmtBytes(store.maxBytes) }}</template></dd></div>
            <div v-if="store.enabled === false"><dt>状态</dt><dd style="color:var(--warn)">服务器上关掉了记录</dd></div>
          </dl>
        </section>
      </div>

      <section class="panel dg-sec">
        <div class="panel-h"><svg-icon name="diag" :size="18" /><h2>每日趋势</h2></div>
        <div v-if="!daily.length" class="muted">没有按天的统计。</div>
        <div v-else class="ov-charts">
          <div v-for="c in CHARTS" :key="c[0]" class="ov-chart">
            <div class="ov-chart-h">{{ c[1] }}<span class="num">最高 {{ num(maxOf(c[0])) }} / 天</span></div>
            <div class="ov-bars" role="img" :aria-label="c[1] + '每日数量'">
              <div v-for="d in daily" :key="d.day" class="ov-col" :title="d.day + '：' + num(d[c[0]]) + ' ' + c[1]">
                <div class="ov-bar">
                  <i :class="c[2]" :style="{ height: hOf(d, c[0], maxOf(c[0])) + '%' }"></i>
                  <span class="num" :style="{ bottom: hOf(d, c[0], maxOf(c[0])) + '%' }">{{ isNum(d[c[0]]) && d[c[0]] > 0 ? (d[c[0]] >= 10000 ? Math.round(d[c[0]] / 1000) + 'k' : d[c[0]]) : '' }}</span>
                </div>
                <em>{{ dayLabel(d.day) }}</em>
              </div>
            </div>
          </div>
        </div>
      </section>
    </template>
  </div>
</template>

<style scoped>
.ov-meter{margin-bottom:16px}
.ov-meter-h{display:flex;align-items:baseline;justify-content:space-between;gap:10px;font-size:13px;color:var(--muted);margin-bottom:6px}
.ov-meter-h b{font-size:20px;font-weight:650;color:var(--fg)}
.ov-meter small{display:block;margin-top:6px;font-size:12px;color:var(--faint);line-height:1.6}
.ov-track{height:8px;border-radius:99px;background:var(--card2);overflow:hidden;min-width:0}
.ov-track i{display:block;height:100%;border-radius:99px;background:var(--brand);min-width:0}
.ov-track i.ok{background:var(--ok)}
.ov-track i.gold{background:var(--gold)}
.ov-src{display:flex;flex-direction:column;gap:9px}
.ov-src > div{display:grid;grid-template-columns:76px minmax(0,1fr) auto;align-items:center;gap:10px;font-size:12.5px;color:var(--muted)}
.ov-src b{color:var(--fg);font-weight:600;min-width:44px;text-align:right}
.ov-charts{display:grid;grid-template-columns:repeat(auto-fit,minmax(240px,1fr));gap:22px}
.ov-chart{min-width:0}
.ov-chart-h{display:flex;align-items:baseline;justify-content:space-between;gap:8px;font-size:13px;font-weight:600;margin-bottom:8px}
.ov-chart-h span{font-size:11.5px;font-weight:400;color:var(--faint)}
.ov-bars{display:flex;align-items:stretch;gap:4px;height:160px}
.ov-col{flex:1 1 0;min-width:0;display:flex;flex-direction:column;gap:4px}
/* 柱子用绝对定位：百分比高度相对这个格子算，不受上面数字、下面日期的高度影响 */
.ov-bar{position:relative;flex:1 1 auto;min-height:0;margin-top:18px;border-bottom:1px solid var(--line)}
.ov-bar i{position:absolute;left:12%;right:12%;bottom:0;border-radius:5px 5px 0 0;background:var(--gold);opacity:.85}
.ov-bar i.bad{background:var(--bad)}
.ov-bar i.warn{background:var(--warn)}
.ov-bar span{position:absolute;left:-4px;right:-4px;margin-bottom:2px;text-align:center;font-size:10.5px;line-height:1.3;color:var(--muted);white-space:nowrap;overflow:hidden}
.ov-col em{flex:none;text-align:center;font-style:normal;font-size:10px;line-height:1.4;color:var(--faint);white-space:nowrap;overflow:hidden}
</style>
