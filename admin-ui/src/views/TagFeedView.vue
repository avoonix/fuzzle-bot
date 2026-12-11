<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'

type Level = 'sure_yes' | 'likely_yes' | 'looser'
type Thresholds = (number | null)[]

interface Pick {
  tag: string
  score: number
  level: Level
  sure_yes: Thresholds
  likely_yes: Thresholds
}

interface Targets {
  sure_yes: number[]
  likely_yes: number[]
  sure_yes_now: number
  likely_yes_now: number
}

interface Item {
  file: string
  sticker: string
  set: string
  title: string | null
  at: string
  thumbnail: string
  tags: string[]
  picks: Pick[]
  suggestions: string[]
  targets: Targets
}

interface Mark extends Pick {
  feed: string
  file: string
  right: boolean
}

interface Judged {
  feed: string
  file: string
  thumbnail: string
}

interface Missed {
  feed: string
  file: string
  tag: string
}

interface RetrainStatus {
  running: boolean
  started: string | null
  finished: string | null
  tags: string | null
  moderation: string | null
}

interface FoundTag {
  tag: string
  category_color: string | null
}

const STORE = 'tag-feed'
const AHEAD = 2
const POLL_MS = 3000
const Z = 1.96
const feeds = [
  { title: 'Random stickers', value: 'random' },
  { title: 'Newest stickers', value: 'new' },
]
const levels: { level: Level; title: string }[] = [
  { level: 'sure_yes', title: 'sure yes' },
  { level: 'likely_yes', title: 'likely yes' },
  { level: 'looser', title: 'only at a looser target' },
]

const stored = JSON.parse(localStorage.getItem(STORE) ?? '{}')
const marks = ref<Mark[]>(stored.marks ?? [])
const judged = ref<Judged[]>(stored.judged ?? [])
const missed = ref<Missed[]>(stored.missed ?? [])
const feed = ref<'random' | 'new'>('random')
const current = ref<Item>()
const queue = ref<Item[]>([])
const fresh = ref(new Set<string>())
const skipped = ref<string[]>([])
const before = ref<[string, string]>()
const frame = ref(0)
const loading = ref(false)
const exhausted = ref(false)
const busy = ref(false)
const error = ref<string>()
const retrain = ref<RetrainStatus>()
const search = ref('')
const found = ref<FoundTag[]>([])
const searchField = ref<HTMLInputElement>()
let generation = 0
let poll: ReturnType<typeof setTimeout> | undefined

const save = () =>
  localStorage.setItem(STORE, JSON.stringify({ marks: marks.value, judged: judged.value, missed: missed.value }))

const request = async (url: string, init?: RequestInit) => {
  const response = await fetch(url, init)
  if (!response.ok) {
    error.value = `${url}: ${response.status} ${await response.text()}`
    throw new Error(error.value)
  }
  return response.json()
}
const post = (url: string, body: unknown) =>
  request(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })

const feedMarks = computed(() => marks.value.filter((m) => m.feed === feed.value))
const feedJudged = computed(() => judged.value.filter((j) => j.feed === feed.value))
const feedMissed = computed(() => missed.value.filter((m) => m.feed === feed.value))
const markOf = (file: string, tag: string) => marks.value.find((m) => m.file === file && m.tag === tag)

// marked picks keep the score they had when clicked; the server sends only unmarked ones
const shown = computed(() => {
  const item = current.value
  if (!item) return []
  const own = marks.value.filter((m) => m.file === item.file && !item.picks.some((p) => p.tag === m.tag))
  return levels.flatMap(({ level }) => [...own, ...item.picks].filter((p) => p.level === level))
})
const open = computed(() => current.value?.picks.length ?? 0)

const wilson = (right: number, of: number) => {
  if (!of) return [0, 1]
  const p = right / of
  const centre = p + (Z * Z) / (2 * of)
  const spread = Z * Math.sqrt((p * (1 - p)) / of + (Z * Z) / (4 * of * of))
  const scale = 1 + (Z * Z) / of
  return [(centre - spread) / scale, (centre + spread) / scale] as const
}
const judge = (right: number, of: number, target: number) => {
  const [low, high] = wilson(right, of)
  return low! >= target ? 'meets' : high! < target ? 'misses' : 'too early'
}

const targets = computed(() => current.value?.targets ?? queue.value[0]?.targets)
const nowIndex = (list: number[] | undefined, now: number | undefined) => list?.findIndex((t) => t === now) ?? -1
const sureNow = computed(() => nowIndex(targets.value?.sure_yes, targets.value?.sure_yes_now))
const likelyNow = computed(() => nowIndex(targets.value?.likely_yes, targets.value?.likely_yes_now))
const reaches = (m: Pick, thresholds: Thresholds, i: number) => thresholds[i] != null && m.score >= thresholds[i]!

const cell = (row: 'sure_yes' | 'likely_yes', i: number) => {
  const target = (row === 'sure_yes' ? targets.value?.sure_yes : targets.value?.likely_yes)?.[i] ?? 0
  const applied = feedMarks.value.filter((m) =>
    row === 'sure_yes'
      ? reaches(m, m.sure_yes, i)
      : reaches(m, m.likely_yes, i) && !reaches(m, m.sure_yes, sureNow.value),
  )
  const right = applied.filter((m) => m.right).length
  return {
    target,
    right,
    of: applied.length,
    perSticker: feedJudged.value.length ? applied.length / feedJudged.value.length : 0,
    verdict: judge(right, applied.length, target),
  }
}
const rows = computed(() =>
  (['sure_yes', 'likely_yes'] as const).map((row) => {
    const cells = [0, 1, 2, 3, 4].map((i) => cell(row, i))
    const meeting = cells.map((c, i) => (c.verdict === 'meets' ? i : -1)).filter((i) => i >= 0)
    return {
      row,
      title: row === 'sure_yes' ? 'sure yes' : 'likely yes',
      cells,
      now: row === 'sure_yes' ? sureNow.value : likelyNow.value,
      best: meeting[0] ?? -1,
    }
  }),
)
const verdict = computed(() => {
  const [sure, likely] = rows.value.map((r) => r.cells[r.now])
  if (!sure || !likely) return { type: 'info' as const, text: "No thresholds for today's targets yet." }
  const part = (name: string, c: typeof sure) =>
    `${name} ${c.right} / ${c.of} right${c.of ? ` (${Math.round((100 * c.right) / c.of)}%)` : ''} · ${c.verdict === 'meets' ? `meets ${Math.round(100 * c.target)}%` : c.verdict}`
  const text = `${part('sure yes', sure)} · ${part('likely yes', likely)}`
  if (sure.verdict === 'meets' && likely.verdict === 'meets')
    return { type: 'success' as const, text: `Can switch on. ${text}` }
  if (sure.verdict === 'misses' || likely.verdict === 'misses')
    return { type: 'error' as const, text: `Don't switch on. ${text}` }
  return { type: 'warning' as const, text: `Too early to call. ${text}` }
})
const percent = (n: number) => `${Math.round(100 * n)}%`

const exclude = () => [
  ...feedJudged.value.map((j) => j.file),
  ...skipped.value,
  ...queue.value.map((i) => i.file),
  ...(current.value ? [current.value.file] : []),
]

const fill = async () => {
  if (loading.value) return
  loading.value = true
  const started = generation
  try {
    while (started === generation && queue.value.length < AHEAD && !exhausted.value) {
      const item: Item | null = await post('/api/tag-feed/next', {
        feed: feed.value,
        before: before.value ?? null,
        exclude: exclude(),
      })
      if (started !== generation) break
      if (!item) exhausted.value = true
      else {
        if (feed.value === 'new') before.value = [item.at, item.sticker]
        queue.value.push(item)
      }
      if (!current.value) advance()
    }
  } catch {
    // the error is shown; the next key tries again
  } finally {
    loading.value = false
    if (started !== generation) fill()
  }
}

const advance = () => {
  current.value = queue.value.shift()
  fresh.value = new Set()
  frame.value = 0
  search.value = ''
  fill()
}

const next = () => {
  const item = current.value
  if (!item || open.value) return
  if (!judged.value.some((j) => j.file === item.file && j.feed === feed.value)) {
    judged.value.push({ feed: feed.value, file: item.file, thumbnail: item.thumbnail })
    save()
  }
  advance()
}

const skip = () => {
  if (current.value && !judged.value.some((j) => j.file === current.value!.file)) skipped.value.push(current.value.file)
  advance()
}

const reopen = async (file: string) => {
  try {
    const item: Item | null = await request(`/api/tag-feed/item/${encodeURIComponent(file)}`)
    if (!item) return
    if (current.value && current.value.file !== file && !judged.value.some((j) => j.file === current.value!.file))
      queue.value.unshift(current.value)
    current.value = item
    fresh.value = new Set()
    frame.value = 0
  } catch {
    // the error is shown
  }
}

const replace = (item: Item | null) => {
  if (!item || item.file !== current.value?.file) return
  const before = new Set(current.value.picks.map((p) => p.tag))
  item.picks.filter((p) => !before.has(p.tag) && !markOf(item.file, p.tag)).forEach((p) => fresh.value.add(p.tag))
  current.value = item
}

const vote = async (tag: string, value: boolean | null) => {
  const item = current.value
  if (!item || busy.value) return
  busy.value = true
  try {
    replace(await post(`/api/tag-feed/${encodeURIComponent(item.file)}/vote`, { tag, vote: value }))
    return true
  } catch {
    return false
  } finally {
    busy.value = false
  }
}

const markPick = async (pick: Pick, right: boolean) => {
  const item = current.value
  if (!item) return
  const old = markOf(item.file, pick.tag)
  const value = old?.right === right ? null : right
  if (!(await vote(pick.tag, value))) return
  marks.value = marks.value.filter((m) => m !== old)
  if (value !== null) {
    const { tag, score, level, sure_yes, likely_yes } = old ?? pick
    marks.value.push({ tag, score, level, sure_yes, likely_yes, feed: feed.value, file: item.file, right: value })
  }
  save()
  const unmarked = shown.value.findIndex((p) => !markOf(item.file, p.tag))
  if (unmarked >= 0) frame.value = unmarked
}

const add = async (tag: string) => {
  const item = current.value
  if (!item) return
  if (item.tags.includes(tag)) return
  const pick = shown.value.find((p) => p.tag === tag)
  if (pick) return markPick(pick, true)
  if (!(await vote(tag, true))) return
  missed.value.push({ feed: feed.value, file: item.file, tag })
  save()
}

const takeBack = async (tag: string) => {
  const item = current.value
  if (!item || !(await vote(tag, null))) return
  missed.value = missed.value.filter((m) => !(m.file === item.file && m.tag === tag))
  save()
}
const isMissed = (tag: string) => missed.value.some((m) => m.file === current.value?.file && m.tag === tag)

watch(search, async (text) => {
  if (!text.trim()) return (found.value = [])
  try {
    const tags: FoundTag[] = await request(`/api/tags?search=${encodeURIComponent(text.trim())}`)
    if (text === search.value) found.value = tags
  } catch {
    // the error is shown
  }
})
const addFound = async () => {
  const top = found.value[0]
  if (!top) return
  await add(top.tag)
  search.value = ''
}

const loadRetrain = async () => {
  clearTimeout(poll)
  try {
    const wasRunning = retrain.value?.running
    retrain.value = await request('/api/retrain')
    if (retrain.value?.running) poll = setTimeout(loadRetrain, POLL_MS)
    else if (wasRunning && current.value) reopen(current.value.file)
  } catch {
    // the error is shown
  }
}
const startRetrain = async () => {
  try {
    retrain.value = await post('/api/retrain', {})
  } catch {
    // refused while a run is going: the status shows it
  }
  loadRetrain()
}
const time = (at: string | null) =>
  at ? new Date(`${at}Z`).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : ''
const result = (r: string | null) => (r ?? '').replace('_', ' ')

const keys: Record<string, () => void> = {
  '+': () => shown.value[frame.value] && markPick(shown.value[frame.value]!, true),
  '=': () => shown.value[frame.value] && markPick(shown.value[frame.value]!, true),
  '-': () => shown.value[frame.value] && markPick(shown.value[frame.value]!, false),
  ArrowUp: () => (frame.value = Math.max(0, frame.value - 1)),
  ArrowDown: () => (frame.value = Math.min(shown.value.length - 1, frame.value + 1)),
  ArrowRight: next,
  ' ': skip,
  '/': () => searchField.value?.focus(),
}
const onKey = (event: KeyboardEvent) => {
  const action = keys[event.key]
  if (action && !(event.target instanceof HTMLInputElement)) {
    event.preventDefault()
    action()
  }
}
const onSearchKey = async (event: KeyboardEvent) => {
  if (event.key === 'Enter') await addFound()
  if (event.key === 'Escape') {
    search.value = ''
    await nextTick()
    searchField.value?.blur()
  }
}

watch(feed, () => {
  generation++
  queue.value = []
  current.value = undefined
  before.value = undefined
  exhausted.value = false
  fill()
})

onMounted(() => {
  window.addEventListener('keydown', onKey)
  loadRetrain()
  fill()
})
onUnmounted(() => {
  window.removeEventListener('keydown', onKey)
  clearTimeout(poll)
})
</script>

<template>
  <v-container fluid class="page">
    <div class="d-flex align-center ga-4 flex-wrap">
      <v-select v-model="feed" :items="feeds" label="Feed" density="compact" hide-details style="max-width: 220px" />
      <span v-if="error" class="text-error">{{ error }}</span>
      <v-spacer />
      <span class="text-body-small text-medium-emphasis">
        <template v-if="retrain?.running">training since {{ time(retrain.started) }}…</template>
        <template v-else-if="retrain?.finished">
          last run {{ time(retrain.finished) }} · tags {{ result(retrain.tags) }} · moderation
          {{ result(retrain.moderation) }}
        </template>
      </span>
      <v-btn color="primary" :disabled="!retrain || retrain.running" @click="startRetrain">Retrain now</v-btn>
    </div>

    <v-alert :type="verdict.type" density="compact" class="my-2">{{ verdict.text }}</v-alert>

    <v-card class="pa-3">
      <div class="text-body-large">
        What if the target were …
        <span class="text-body-small text-medium-emphasis"
          >right / marked, tags per sticker, verdict against its own target · ★ loosest that meets</span
        >
      </div>
      <div v-for="r in rows" :key="r.row" class="d-flex align-center ga-2 mt-2">
        <div class="row-title">{{ r.title }}</div>
        <div v-for="(c, i) in r.cells" :key="i" :class="['cell', c.verdict.replace(' ', '-'), { now: i === r.now }]">
          <div class="font-weight-bold">
            {{ percent(c.target) }}<span v-if="i === r.now"> (now)</span><span v-if="i === r.best"> ★</span>
          </div>
          <div>{{ c.right }} / {{ c.of }}<span v-if="c.of"> ({{ percent(c.right / c.of) }})</span></div>
          <div class="text-body-small">{{ c.perSticker.toFixed(1) }} tags / sticker · {{ c.verdict }}</div>
        </div>
      </div>
      <div class="text-body-small text-medium-emphasis mt-2">
        Missed: {{ feedMissed.length }} tags you added that the model never picked, on
        {{ new Set(feedMissed.map((m) => m.file)).size }} stickers (not counted above) ·
        {{ feedJudged.length }} stickers judged in this feed
      </div>
    </v-card>

    <v-card v-if="current" class="pa-4 mt-4 d-flex ga-6">
      <div>
        <img :src="current.thumbnail" width="384" height="384" class="sticker" />
        <div class="text-body-small mt-1">
          <a :href="`https://t.me/addstickers/${current.set}`" target="_blank">{{ current.title ?? current.set }}</a> ·
          {{ current.at }}
        </div>
        <div class="text-body-small">
          {{ open ? `${open} picks to mark` : 'all picks marked: → for the next sticker' }}
        </div>
      </div>
      <div class="flex-grow-1">
        <div v-for="{ level, title } in levels" :key="level" class="d-flex align-start ga-2 mb-3">
          <div class="label">{{ title }}</div>
          <div class="d-flex flex-wrap ga-2">
            <div
              v-for="pick in shown.filter((p) => p.level === level)"
              :key="pick.tag"
              :class="[
                'pick',
                {
                  framed: shown[frame]?.tag === pick.tag,
                  right: markOf(current.file, pick.tag)?.right === true,
                  wrong: markOf(current.file, pick.tag)?.right === false,
                },
              ]"
              @click="frame = shown.findIndex((p) => p.tag === pick.tag)"
            >
              <b>{{ pick.tag }}</b>
              <span class="text-medium-emphasis">{{ pick.score.toFixed(2) }}</span>
              <span v-if="fresh.has(pick.tag)" class="text-info text-body-small">new</span>
              <v-btn
                size="x-small"
                :variant="markOf(current.file, pick.tag)?.right === true ? 'flat' : 'outlined'"
                color="success"
                @click.stop="markPick(pick, true)"
                >+</v-btn
              >
              <v-btn
                size="x-small"
                :variant="markOf(current.file, pick.tag)?.right === false ? 'flat' : 'outlined'"
                color="error"
                @click.stop="markPick(pick, false)"
                >−</v-btn
              >
            </div>
          </div>
        </div>
        <div class="d-flex align-start ga-2 mb-3">
          <div class="label">tags</div>
          <div class="d-flex flex-wrap ga-1">
            <v-chip
              v-for="tag in current.tags"
              :key="tag"
              size="small"
              :closable="isMissed(tag)"
              @click:close="takeBack(tag)"
              >{{ tag }}</v-chip
            >
          </div>
        </div>
        <div class="d-flex align-start ga-2 mb-3">
          <div class="label">add tag</div>
          <div class="search">
            <input ref="searchField" v-model="search" placeholder="search a tag ( / )" @keydown="onSearchKey" />
            <div v-if="found.length" class="found">
              <div
                v-for="(t, i) in found.slice(0, 8)"
                :key="t.tag"
                :class="{ top: i === 0 }"
                @click="add(t.tag).then(() => (search = ''))"
              >
                <span class="dot" :style="{ background: t.category_color ?? 'grey' }" />{{ t.tag }}
              </div>
            </div>
          </div>
        </div>
        <div class="d-flex align-start ga-2">
          <div class="label">bot suggests</div>
          <div class="d-flex flex-wrap ga-1">
            <v-chip
              v-for="tag in current.suggestions"
              :key="tag"
              size="small"
              color="primary"
              variant="tonal"
              @click="add(tag)"
              >{{ tag }}</v-chip
            >
          </div>
        </div>
      </div>
    </v-card>
    <div v-else class="text-body-small font-italic mt-4">
      {{ loading ? 'loading the next sticker…' : exhausted ? 'no more stickers' : '' }}
    </div>

    <div class="text-title-small mt-4">Judged (click to reopen)</div>
    <div class="d-flex flex-wrap ga-2">
      <div v-for="j in [...feedJudged].reverse().slice(0, 40)" :key="j.file" class="judged" @click="reopen(j.file)">
        <img :src="j.thumbnail" loading="lazy" width="88" height="88" />
        <div class="text-body-small">
          {{ feedMarks.filter((m) => m.file === j.file && m.right).length }}+
          {{ feedMarks.filter((m) => m.file === j.file && !m.right).length }}−
        </div>
      </div>
    </div>

    <div class="footer text-body-small text-medium-emphasis">
      + yes on the framed pick · − no · ↑ ↓ move the frame · → next sticker (once every pick is marked) · Space skip · /
      search (Enter adds the top match, Esc leaves) · click a mark again to take it back
    </div>
  </v-container>
</template>

<style scoped>
.page {
  padding-bottom: 48px;
}
.row-title,
.label {
  width: 120px;
  flex-shrink: 0;
  font-weight: bold;
  opacity: 0.7;
}
.cell {
  flex: 1;
  padding: 6px 10px;
  border: 1px solid rgba(128, 128, 128, 0.4);
  border-radius: 6px;
}
.cell.meets {
  background: rgba(var(--v-theme-success), 0.15);
}
.cell.misses {
  background: rgba(var(--v-theme-error), 0.15);
}
.cell.too-early {
  background: rgba(var(--v-theme-warning), 0.12);
}
.cell.now {
  outline: 2px solid rgb(var(--v-theme-primary));
}
.sticker {
  object-fit: contain;
}
.pick {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 8px;
  border: 1px solid rgba(128, 128, 128, 0.4);
  border-radius: 8px;
  background: rgba(var(--v-theme-warning), 0.12);
  cursor: pointer;
}
.pick.right {
  background: rgba(var(--v-theme-success), 0.18);
}
.pick.wrong {
  background: rgba(var(--v-theme-error), 0.18);
}
.pick.framed {
  outline: 3px solid rgb(var(--v-theme-primary));
}
.search {
  position: relative;
  width: 420px;
}
.search input {
  width: 100%;
  padding: 6px 10px;
  border: 1px solid rgb(var(--v-theme-primary));
  border-radius: 6px;
  color: inherit;
}
.found {
  position: absolute;
  z-index: 1;
  width: 100%;
  background: rgb(var(--v-theme-surface));
  border: 1px solid rgba(128, 128, 128, 0.4);
  border-radius: 6px;
}
.found > div {
  padding: 4px 10px;
  cursor: pointer;
}
.found > .top {
  background: rgba(var(--v-theme-primary), 0.15);
}
.dot {
  display: inline-block;
  width: 10px;
  height: 10px;
  border-radius: 50%;
  margin-right: 8px;
}
.judged {
  cursor: pointer;
  text-align: center;
}
.footer {
  position: fixed;
  bottom: 0;
  left: 0;
  right: 0;
  padding: 8px 24px;
  background: rgb(var(--v-theme-surface));
  border-top: 1px solid rgba(128, 128, 128, 0.3);
}
</style>
