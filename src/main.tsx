import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import './styles.css'

// Marca a janela como oculta para o CSS pausar as animações infinitas (bateria).
const marcarOculto = () => document.documentElement.setAttribute('data-oculto', document.hidden ? '1' : '0')
document.addEventListener('visibilitychange', marcarOculto)
marcarOculto()

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
)
