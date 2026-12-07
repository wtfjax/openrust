//! Minimal interface text in Portuguese (default) and English.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Pt,
    En,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Pt => "pt",
            Lang::En => "en",
        }
    }
    pub fn from_code(c: &str) -> Lang {
        if c == "en" { Lang::En } else { Lang::Pt }
    }
}

const TABLE: &[(&str, &str, &str)] = &[
    ("agents", "Agentes", "Agents"),
    ("new_agent", "＋ Novo agente", "＋ New agent"),
    ("settings", "⚙ Configurações", "⚙ Settings"),
    ("no_agents", "Nenhum agente ainda. Crie o primeiro para começar.", "No agents yet. Create the first one to get started."),
    ("pick_agent", "Selecione um agente à esquerda.", "Select an agent on the left."),
    ("composer_hint", "Mensagem para o agente… (Enter envia, Shift+Enter quebra linha)", "Message the agent… (Enter sends, Shift+Enter new line)"),
    ("send", "Enviar", "Send"),
    ("stop", "⏹ Parar", "⏹ Stop"),
    ("pause", "⏸ Pausar fila", "⏸ Pause queue"),
    ("resume", "▶ Retomar fila", "▶ Resume queue"),
    ("edit", "✏ Editar", "✏ Edit"),
    ("folder", "📂 Pasta", "📂 Folder"),
    ("new_session", "↺ Nova sessão", "↺ New session"),
    ("clear_chat", "🗑 Limpar conversa", "🗑 Clear chat"),
    ("delete", "Excluir agente", "Delete agent"),
    ("confirm_delete", "Excluir este agente e a conversa? A pasta de trabalho é mantida.", "Delete this agent and its chat? Its workspace folder is kept."),
    ("cancel", "Cancelar", "Cancel"),
    ("save", "Salvar", "Save"),
    ("create", "Criar", "Create"),
    ("name", "Nome", "Name"),
    ("provider", "Provedor", "Provider"),
    ("model", "Modelo", "Model"),
    ("model_hint", "padrão do provedor", "provider default"),
    ("instructions", "Instruções", "Instructions"),
    ("instructions_hint", "Quem é este agente, como deve trabalhar, o que evitar…", "Who this agent is, how it should work, what to avoid…"),
    ("workspace", "Pasta de trabalho", "Workspace folder"),
    ("endpoint", "Endpoint", "Endpoint"),
    ("api_key", "Chave de API", "API key"),
    ("command", "Comando ACP", "ACP command"),
    ("not_found", "não encontrado", "not found"),
    ("detecting", "detectando…", "detecting…"),
    ("queued", "na fila", "queued"),
    ("working", "Trabalhando", "Working"),
    ("thinking", "Raciocínio", "Reasoning"),
    ("actions", "ações", "actions"),
    ("you", "Você", "You"),
    ("from", "Mensagem de", "Message from"),
    ("paused", "pausado", "paused"),
    ("language", "Idioma", "Language"),
    ("theme", "Tema", "Theme"),
    ("dark", "Escuro", "Dark"),
    ("light", "Claro", "Light"),
    ("providers", "Provedores detectados", "Detected providers"),
    ("data", "Dados locais", "Local data"),
    ("open", "Abrir", "Open"),
    ("close", "Fechar", "Close"),
    ("about", "Sobre", "About"),
    ("warning", "Os agentes rodam com acesso total: podem ler e alterar arquivos, executar comandos e usar a rede sem pedir confirmação. Use apenas com tarefas em que você confia.", "Agents run with full access: they can read and change files, run commands and use the network without asking. Only use them for tasks you trust."),
    ("about_text", "OpenRust é um port não oficial do OpenBot para Rust, sem vínculo com a Synthetify Labs / Nightly Labs. Uso não comercial, sob a PolyForm Noncommercial License 1.0.0.", "OpenRust is an unofficial Rust port of OpenBot, not affiliated with Synthetify Labs / Nightly Labs. Noncommercial use under the PolyForm Noncommercial License 1.0.0."),
    ("remove", "remover", "remove"),
    ("models", "modelos", "models"),
    ("empty_chat", "Comece a conversa. As mensagens entram numa fila e o agente responde uma por vez.", "Start the conversation. Messages are queued and the agent answers one at a time."),
];

pub fn t(lang: Lang, key: &str) -> &'static str {
    TABLE
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, pt, en)| if lang == Lang::Pt { *pt } else { *en })
        .unwrap_or("?")
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys_are_unique() {
        let mut keys: Vec<_> = super::TABLE.iter().map(|r| r.0).collect();
        keys.sort();
        let n = keys.len();
        keys.dedup();
        assert_eq!(n, keys.len());
    }
}
