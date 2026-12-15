import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import 'glisse/styles.css'
import App from './App'
import './styles.css'

const root = document.getElementById('root')
if (!root) throw new Error('plugin root is missing')

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
