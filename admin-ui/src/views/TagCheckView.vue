<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'

interface CheckedTag {
  tag: string
  model: boolean
  clip: boolean
}

interface Item {
  file: string
  set: string
  thumbnail: string
  tags: CheckedTag[]
}

type Mark = 'right' | 'wrong' | undefined

const items = ref<Item[]>([])
const marks = ref<Record<string, Mark>>({})
const result = ref<string>()
const error = ref<string>()
const key = (item: Item, tag: CheckedTag) => `${item.file} ${tag.tag}`
const marked = computed(() => Object.values(marks.value).filter((m) => m).length)

const cycle = (item: Item, tag: CheckedTag) => {
  const k = key(item, tag)
  marks.value[k] = marks.value[k] === undefined ? 'right' : marks.value[k] === 'right' ? 'wrong' : undefined
}

const load = async () => {
  error.value = undefined
  marks.value = {}
  const response = await fetch('/api/tag-check')
  if (!response.ok) {
    error.value = `${response.status} ${await response.text()}`
    return
  }
  items.value = await response.json()
}

const tally = () => {
  const sides = { model: { right: 0, wrong: 0, only: 0 }, clip: { right: 0, wrong: 0, only: 0 } }
  for (const item of items.value) {
    for (const tag of item.tags) {
      const mark = marks.value[key(item, tag)]
      if (!mark) continue
      for (const side of ['model', 'clip'] as const) {
        if (!tag[side]) continue
        sides[side][mark] += 1
        if (mark === 'right' && !tag[side === 'model' ? 'clip' : 'model']) sides[side].only += 1
      }
    }
  }
  const precision = (s: { right: number; wrong: number }) => (s.right + s.wrong ? `${Math.round((100 * s.right) / (s.right + s.wrong))}%` : '–')
  return `model: ${precision(sides.model)} right, ${sides.model.only} right tags only it found · CLIP: ${precision(sides.clip)} right, ${sides.clip.only} right tags only it found`
}

const submit = async () => {
  const decisions = items.value.flatMap((item) =>
    item.tags.filter((tag) => marks.value[key(item, tag)]).map((tag) => [item.file, tag.tag, marks.value[key(item, tag)] === 'right']),
  )
  const response = await fetch('/api/tag-check/confirm', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ decisions }),
  })
  if (!response.ok) {
    error.value = `${response.status} ${await response.text()}`
    return
  }
  result.value = tally()
  await load()
}

onMounted(load)
</script>

<template>
  <v-container fluid>
    <p>Tags from CLIP and from the tag model, mixed and unlabelled. Click once for right, twice for wrong. Right tags become your votes.</p>
    <div class="d-flex align-center ga-4">
      <v-btn color="primary" :disabled="!marked" @click="submit">Confirm</v-btn>
      <v-btn @click="load">other stickers</v-btn>
      <span v-if="result">{{ result }}</span>
      <span v-if="error" class="text-error">{{ error }}</span>
    </div>
    <div v-for="item in items" :key="item.file" class="d-flex align-center ga-4 my-2">
      <img :src="item.thumbnail" loading="lazy" width="128" height="128" />
      <div class="d-flex flex-wrap ga-1">
        <v-chip
          v-for="tag in item.tags"
          :key="tag.tag"
          :color="marks[key(item, tag)] === 'right' ? 'success' : marks[key(item, tag)] === 'wrong' ? 'error' : undefined"
          @click="cycle(item, tag)"
        >
          {{ tag.tag }}
        </v-chip>
      </div>
    </div>
  </v-container>
</template>
