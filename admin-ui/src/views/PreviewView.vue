<script setup lang="ts">
import { useFetch } from '@vueuse/core'
import { computed, ref } from 'vue'

interface PreviewItem {
  file: string
  thumbnail: string
  set: string
  publish: string[]
  unpublish: string[]
  moderation?: 'hide' | 'ban'
}

interface TagInfo {
  tag: string
  average_precision?: number
  sure_yes?: number
  likely_yes?: number
  sure_no?: number
}

const kinds = [
  { title: 'Any change', value: '' },
  { title: 'Tags that would become public', value: 'publish' },
  { title: 'Tags that would stop being public', value: 'unpublish' },
  { title: 'Would hide', value: 'hide' },
  { title: 'Would ban', value: 'ban' },
]
const kind = ref('')
const modelVotes = ref(true)
const sureNo = ref(true)
const minVotes = ref(2)
const classifier = ref(true)
const tag = ref('')
const url = computed(() => {
  const params = new URLSearchParams({
    model_votes: String(modelVotes.value),
    sure_no: String(sureNo.value),
    min_votes: String(minVotes.value),
    classifier: String(classifier.value),
    tag: tag.value.trim(),
  })
  if (kind.value) params.set('kind', kind.value)
  return `/api/model-preview?${params}`
})
const { data, error, execute } = useFetch(url, { refetch: true }).json<{ items: PreviewItem[]; tag?: TagInfo }>()
const percent = (value?: number) => (value === undefined || value === null ? '–' : `${(100 * value).toFixed(1)}%`)
</script>

<template>
  <v-container fluid>
    <p>What would change with the settings below. Nothing here changes anything.</p>
    <div class="d-flex flex-wrap align-center ga-4">
      <v-checkbox v-model="modelVotes" label="model votes" density="compact" hide-details />
      <v-checkbox v-model="sureNo" label="sure no" density="compact" hide-details />
      <v-select v-model="minVotes" :items="[1, 2]" label="n" density="compact" hide-details style="max-width: 80px" />
      <v-checkbox v-model="classifier" label="classifier" density="compact" hide-details />
      <v-select v-model="kind" :items="kinds" label="Show" density="compact" hide-details style="max-width: 320px" />
      <v-text-field v-model="tag" label="tag" density="compact" hide-details style="max-width: 200px" />
      <v-btn @click="execute()">other stickers</v-btn>
      <span v-if="error" class="text-error">{{ error }}</span>
    </div>
    <p v-if="data?.tag">
      {{ data.tag.tag }}: held-out average precision {{ data.tag.average_precision?.toFixed(3) ?? '–' }}, sure yes from
      {{ percent(data.tag.sure_yes) }}, likely yes from {{ percent(data.tag.likely_yes) }}, sure no up to {{ percent(data.tag.sure_no) }}
    </p>
    <div v-for="item in data?.items ?? []" :key="item.file" class="d-flex ga-4 my-2">
      <img :src="item.thumbnail" loading="lazy" width="128" height="128" />
      <div>
        <router-link :to="{ name: 'banSetView', params: { setId: item.set } }">{{ item.set }}</router-link>
        <div v-if="item.publish.length">would become public: {{ item.publish.join(', ') }}</div>
        <div v-if="item.unpublish.length">would stop being public: {{ item.unpublish.join(', ') }}</div>
        <div v-if="item.moderation">would {{ item.moderation }}</div>
      </div>
    </div>
  </v-container>
</template>
