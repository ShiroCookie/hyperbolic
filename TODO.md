# Offene Punkte

Beim nächsten Release mit erledigen.

- [ ] **Seitenleiste, Status-Kasten:** „Zielordner (RAM-Disk)“ und „25,1 GB frei“ stehen in einer Zeile und
  überlappen sich bei 220 px Breite (gemeldet mit v0.6.0). Lösung: Bezeichnung kürzen und abschneiden
  (`min_w_0` + `truncate`), Abstand zwischen beiden, oder den Wert in eine eigene Zeile darunter setzen.
  Stelle: `render_sidebar` in `src/main.rs`.
