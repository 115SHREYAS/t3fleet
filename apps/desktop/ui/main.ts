import { mount } from 'svelte'
import App from './App.svelte'
import './style.css'
const target = document.getElementById('root')
if (!target) throw new Error('Missing application root')
mount(App, {target})
