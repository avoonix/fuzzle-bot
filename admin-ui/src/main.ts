import { createApp } from 'vue'
import 'vuetify/styles'
import './assets/main.css'
import { createVuetify } from 'vuetify'
import * as components from 'vuetify/components'
import * as directives from 'vuetify/directives'

import App from './App.vue'
import router from './router'

const vuetify = createVuetify({
  components,
  directives,
  defaults: {
    VBtn: { class: 'text-uppercase' },
  },
  theme: {
    defaultTheme: 'dark',
  },
})

const app = createApp(App)

app.use(vuetify)
app.use(router)

app.mount('#app')
