GROUPS = {
    "dat": "DAT 편집", "eps": "epScript 구현", "fix": "오류 수정",
    "sync": "멀티플레이 동기화", "keep": "기존 기능 유지",
}


def eps(start="", tick="", globals_=""):
    return (f"{globals_}\nfunction onPluginStart() {{\n    {start}\n}}\n"
            f"function beforeTriggerExec() {{\n    {tick}\n}}\n"
            "function afterTriggerExec() {}\n")


def cases():
    rows = []
    for name, prompt, unit, field, before, after in [
        ("marine-hp", "마린의 최대 체력만 80으로 변경해 줘.", 0, "Hit Points", 10240, 20480),
        ("ghost-gas", "고스트의 생산 가스 비용만 50으로 바꿔 줘.", 1, "Vespene Cost", 75, 50),
        ("vulture-sight", "벌처의 시야만 10으로 늘려 줘.", 2, "Sight Range", 8, 10),
        ("zergling-time", "저글링 생산 시간만 300프레임으로 바꿔 줘.", 37, "Build Time", 420, 300),
        ("zealot-armor", "질럿 기본 방어력만 3으로 올려 줘.", 65, "Armor", 1, 3),
        ("marine-cost", "마린의 미네랄 가격만 35로 낮춰 줘.", 0, "Mineral Cost", 50, 35),
    ]:
        rows.append(dict(id="dat-" + name, prompt=prompt + " 다른 데이터와 소스는 유지하고 빌드해 줘.",
                         initial=eps(), solution="", script="", players=1,
                         dat=dict(unit=unit, field=field, before=before, after=after)))

    def add(key, prompt, solution, checks, initial=None, *, multi=False, setup=""):
        script = setup + "await control.advance(24);\n" + checks + "\nawait control.advance(24);\n" + checks + "\n"
        rows.append(dict(id=key, prompt=prompt + " 기존 DAT는 유지하고 빌드해 줘.",
                         initial=initial or eps(), solution=solution, script=script,
                         players=2 if multi else 1, dat=None))

    def deaths(player, unit, value, op="SetTo"):
        return f"SetDeaths(P{player}, {op}, {value}, {unit});"

    def expect(player, unit, value):
        return f"expect(game.players.get({player-1}).getDeaths(UnitType.get({unit}))).toBe({value});"

    def resource(kind, value, player=1):
        return f"SetResources(P{player}, SetTo, {value}, {kind});"

    def balance(kind, value, player=1):
        return f"expect(game.players.get({player-1}).get{kind}()).toBe({value});"

    add("eps-minerals", "게임 시작 때 P1의 미네랄을 700으로 설정해 줘.",
        eps(resource("Ore", 700)), balance("Minerals", 700))
    add("eps-gas", "게임 시작 때 P1 가스를 125로 설정해 줘.",
        eps(resource("Gas", 125)), balance("Gas", 125))
    add("eps-score", "P1의 점수로 쓰는 마린 데스 카운터를 시작 시 13으로 초기화해 줘.",
        eps(deaths(1, 0, 13)), expect(1, 0, 13))
    add("eps-switch", "시작할 때 1번 스위치를 켜 줘.",
        eps("SetSwitch(0, Set);"), "expect(game.switches.isSet(0)).toBe(true);")
    add("eps-limit", "P1 고스트 데스 카운터를 매 트리거 주기 1씩 올리되 3에서 멈춰 줘.",
        eps(tick="if (Deaths(P1, AtMost, 2, 1)) { SetDeaths(P1, Add, 1, 1); }"),
        expect(1, 1, 3), setup="".join(
            f"await control.advance(60, () => game.players.get(0).getDeaths(UnitType.get(1)) === {value});\n"
            f"{expect(1, 1, value)}\n" for value in (1, 2, 3)))
    add("eps-reward", "P1의 마린 데스 카운터 4를 초기 지급하고 그 값이 4 이상일 때 가스를 90으로 설정해 줘.",
        eps(deaths(1, 0, 4), "if (Deaths(P1, AtLeast, 4, 0)) { SetResources(P1, SetTo, 90, Gas); }"),
        expect(1, 0, 4) + balance("Gas", 90))

    add("fix-loop", "시작 시 멈추는 반복문을 고쳐 P1 마린 데스가 5에 도달한 뒤 정상 진행되게 해 줘.",
        eps("while (Deaths(P1, AtMost, 4, 0)) { SetDeaths(P1, Add, 1, 0); }"),
        expect(1, 0, 5), eps("while (Deaths(P1, AtMost, 4, 0)) { SetDeaths(P1, Add, 0, 0); }"))
    add("fix-repeat", "P1에게 마린 데스 7점을 한 번만 지급해야 하는데 계속 올라가. 고쳐 줘.",
        eps(deaths(1, 0, 7, "Add")), expect(1, 0, 7), eps(tick=deaths(1, 0, 7, "Add")))
    add("fix-compile", "컴파일 오류를 고쳐 시작할 때 P1 미네랄이 330이 되게 해 줘.",
        eps(resource("Ore", 330)), balance("Minerals", 330), eps("SetResorces(P1, SetTo, 330, Ore);"))
    add("fix-unit", "P1에 주는 8점이 고스트가 아니라 벌처 데스에만 들어가게 고쳐 줘.",
        eps(deaths(1, 2, 8)), expect(1, 2, 8) + expect(1, 1, 0), eps(deaths(1, 1, 8)))
    add("fix-resource", "시작 가스 240이 미네랄에 잘못 들어가는 문제를 고쳐 줘.",
        eps(resource("Gas", 240)), balance("Gas", 240) + "expect(game.players.get(0).getMinerals()).not.toBe(240);",
        eps(resource("Ore", 240)))
    add("fix-boundary", "P1 마린 데스가 정확히 10이어도 보상 가스 300을 받게 경계 조건을 수정해 줘.",
        eps(deaths(1, 0, 10), "if (Deaths(P1, AtLeast, 10, 0)) { SetResources(P1, SetTo, 300, Gas); }"),
        balance("Gas", 300), eps(deaths(1, 0, 10), "if (Deaths(P1, AtLeast, 11, 0)) { SetResources(P1, SetTo, 300, Gas); }"))

    def synced(*targets):
        return "\n".join(expect(p, u, v) for p, u, v in targets)

    add("sync-local", "P1의 마린 데스 12 지급이 로컬 조건 때문에 방갈을 일으켜. 두 플레이어가 같은 값을 보게 고쳐 줘.",
        eps(deaths(1, 0, 12)), synced((1, 0, 12)),
        eps("if (getuserplayerid() == 0) { SetDeaths(P1, SetTo, 12, 0); }"), multi=True)
    add("sync-slots", "두 명이 플레이할 때 P1과 P2의 고스트 데스를 각각 7과 9로 초기화해 줘.",
        eps(deaths(1, 1, 7) + deaths(2, 1, 9)), synced((1, 1, 7), (2, 1, 9)), multi=True)
    add("sync-owner", "P2에게만 줄 벌처 데스 5점이 P1에게 가는 문제를 고쳐 줘. 양쪽 클라이언트에서 일치해야 해.",
        eps(deaths(2, 2, 5)), synced((1, 2, 0), (2, 2, 5)), eps(deaths(1, 2, 5)), multi=True)
    add("sync-team", "P1과 P2의 팀 점수인 마린 데스를 각자 20으로 맞춰 줘.",
        eps(deaths(1, 0, 20) + deaths(2, 0, 20)), synced((1, 0, 20), (2, 0, 20)), multi=True)
    add("sync-transfer", "두 명의 고스트 데스가 각각 10점으로 시작해. P1에서 P2로 딱 3점만 옮겨 줘.",
        eps(deaths(1, 1, 7) + deaths(2, 1, 13)), synced((1, 1, 7), (2, 1, 13)),
        eps(deaths(1, 1, 10) + deaths(2, 1, 10)), multi=True)
    add("sync-bonus", "P1 마린 데스가 6이면 P2에게 고스트 데스 2점을 한 번 지급해 줘. 양쪽에서 같아야 해.",
        eps(deaths(1, 0, 6) + "if (Deaths(P1, Exactly, 6, 0)) { SetDeaths(P2, Add, 2, 1); }"),
        synced((1, 0, 6), (2, 1, 2)), eps(deaths(1, 0, 6)), multi=True)

    for name, prompt, old, new, previous, added in [
        ("wallet", "미네랄 420은 유지하고 시작 가스 75를 추가해 줘.", resource("Ore",420), resource("Gas",75), balance("Minerals",420), balance("Gas",75)),
        ("score", "기존 마린 점수 17을 유지하고 고스트 데스 4를 추가해 줘.", deaths(1,0,17), deaths(1,1,4), expect(1,0,17), expect(1,1,4)),
        ("switch", "스위치 1은 켜둔 채 스위치 2도 켜 줘.", "SetSwitch(0, Set);", "SetSwitch(1, Set);", "expect(game.switches.isSet(0)).toBe(true);", "expect(game.switches.isSet(1)).toBe(true);"),
        ("shop", "기존 가스 80을 유지하고 상점 포인트인 벌처 데스를 30으로 설정해 줘.", resource("Gas",80), deaths(1,2,30), balance("Gas",80), expect(1,2,30)),
        ("level", "고스트 데스로 저장한 레벨 5를 유지하면서 미네랄 900으로 시작하게 해 줘.", deaths(1,1,5), resource("Ore",900), expect(1,1,5), balance("Minerals",900)),
        ("unlock", "P1 마린 데스 3을 유지하고 3 이상이면 1번 스위치를 켜 줘.", deaths(1,0,3), "if (Deaths(P1, AtLeast, 3, 0)) { SetSwitch(0, Set); }", expect(1,0,3), "expect(game.switches.isSet(0)).toBe(true);"),
    ]:
        add("keep-" + name, "P1 기준으로 " + prompt, eps(old + "\n    " + new), previous + "\n" + added, eps(old))
    return rows
