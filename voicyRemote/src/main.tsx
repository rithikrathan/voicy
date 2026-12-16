import React from 'react';
import ReactDOM from 'react-dom/client';
import App from './App';
import './index.css';

window.addEventListener('error', (e) => {
  console.error('[VoicyWebError]', e.error || e.message);
  const el = document.getElementById('root');
  if (el && !el.children.length) {
    el.innerHTML = `<div style="color:red;padding:20px;font-family:monospace;background:#111;height:100vh;"><h3>Voicy Startup Error:</h3><pre>${e.message}\n${e.error?.stack || ''}</pre></div>`;
  }
});

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
