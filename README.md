<div align="center">
  <img src="./assets/logo.png" alt="Magic Explore Logo" width="140" />
  <h1>Magic Explore</h1>
  <p><strong>Barra de busca flutuante ultraleve para Windows 10 e 11</strong></p>
  <p>
    <a href="./downloads/Magic_Explore_Setup.exe"><strong>⬇ Baixar Instalador (.exe)</strong></a> ·
    <a href="./downloads/Magic_Explore_Portable.exe"><strong>Executável Portátil (.exe)</strong></a>
  </p>
</div>

---

## ✨ Destaques

- **Atalho Nativo `Win + Space` (`WH_KEYBOARD_LL`):** Substitui o atalho de troca de idioma do Windows mediante sua autorização (na instalação ou nas configurações), bloqueia a abertura acidental do Menu Iniciar ao soltar a tecla `Win` e fecha instantaneamente com `Esc`.
- **Busca ao Vivo de Aplicativos:** Indexa em memória os atalhos do Menu Iniciar, Área de Trabalho e aplicativos da Microsoft Store (`Get-StartApps`) com seus ícones reais. A barra permanece fixa no centro da tela e a lista abre sempre para baixo.
- **`1× Enter` vs `2× Enter` Inteligente:**
  - **Com aplicativo correspondente:** `1× Enter` abre o programa selecionado na hora.
  - **Sem aplicativo correspondente:**
    - `1× Enter` (~280 ms) → Abre o **Windows Explorer** pesquisando o termo no computador inteiro (`search-ms:`).
    - `2× Enter` (duplo Enter rápido) → Abre seu **navegador padrão** (ex.: Firefox) pesquisando direto no **Google**.
- **Iniciar com o Windows:** Registrado automaticamente apontando para o executável instalado (`magic-explore.exe --autostart`) com auto-reparo automático na inicialização.
- **Fundo da Tela Opaco (Opcional):** Opção no menu de Configurações para cobrir o restante do monitor com um fundo escuro focado enquanto a barra está aberta.
- **Aviso Automático em Telas de Administrador:** Monitora via `EVENT_SYSTEM_FOREGROUND` (`0% CPU` quando parado) e exibe uma cápsula flutuante discreta por 3 segundos (*sem roubar o foco*) quando uma janela em modo Administrador pausa o atalho global.
- **Exceção Automática no Windows Defender:** O instalador NSIS oferece registrar automaticamente a pasta nas exceções do Windows Defender antes da extração.

---

## 🛠️ Stack

- **Backend Nativo:** Rust + Tauri v2 + Win32 API (`WH_KEYBOARD_LL`, `SetWinEventHook`, `IShellItemImageFactory`, `window-vibrancy` Acrylic)
- **Frontend:** HTML5 + CSS3 + JavaScript Vanilla
- **Instalador:** NSIS (`installer.nsh`)
