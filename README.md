# ExileCodex

Ferramentas leves em Rust para **Path of Exile 2**: preço de itens, overlay de preço, filtro de loot guiado pelo mercado, conselheiro de venda, lista de compras e cálculo de builds com o Path of Building PoE2 embutido. Funciona com o cliente em inglês e em português (pt-BR).

## Compilar
Requisitos: Rust (MSVC) e Visual Studio Build Tools (C++).
```powershell
.\build.ps1
```
Binários em `target\release\`: `exc.exe` (CLI) e `exc-overlay.exe` (overlay).

## Uso rápido
| Comando | O que faz |
|---|---|
| `exc sync` | Atualiza preços (poe.ninja, liga atual) e nomes pt→en |
| `exc price item.txt` | Preço do item copiado com Ctrl+C (raros pelo trade2) |
| `exc trade price\|url item.txt` | Busca no trade2 com os mods do item |
| `exc advise sell itens.txt [--plan plano.json]` | VENDER / GUARDAR / LIXO para vários itens |
| `exc advise shop plano.json --have-ex N` | Lista de compras com custo e quanto falta |
| `exc filter gen [--bases "A,B"] [--uniques "X"]` | Filtro do NeverSink com tiers pelos preços atuais |
| `exc build setup` | Baixa os scripts do Path of Building PoE2 (~35 MB) |
| `exc build calc\|diff\|whatif\|rank\|tree search\|export` | Cálculo e comparação de builds |

`--json` em qualquer comando dá saída estruturada. Os comandos `exc build` usam um processo do Path of Building mantido aberto em segundo plano (~50–170 ms por chamada depois da primeira); `exc build stop` o encerra. `--item` aceita itens copiados do cliente em português.

**Overlay:** rode `exc-overlay.exe`, passe o mouse sobre um item no jogo e aperte **Ctrl+D**. Ctrl+Shift+Q fecha. Ele só lê o texto que o próprio jogo copia (Ctrl+Alt+C); não lê a memória do jogo nem automatiza nada.

## Plano da build (`plano.json`)
```json
{ "uniques": ["Crown of Thorns"], "bases": [{ "base": "Skinning Knife", "min_ilvl": 20 }], "currency_target_ex": 500 }
```
Nomes em inglês ou português.

## Fontes de dados
[poe.ninja](https://poe.ninja) (preços), API oficial do trade2, [Path of Building PoE2](https://github.com/PathOfBuildingCommunity/PathOfBuilding-PoE2) (MIT), [filtro do NeverSink](https://github.com/NeverSinkDev/NeverSink-Filter-for-PoE2), nomes pt→en do [Exiled Exchange 2](https://github.com/Kvan7/Exiled-Exchange-2) (MIT).

Projeto de fã, sem vínculo com a Grinding Gear Games.

## Licença
MIT
