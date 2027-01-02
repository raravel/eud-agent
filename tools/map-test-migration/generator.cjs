// Transform only syntax nodes. Never execute the input project.
const ts = require('../../panel/node_modules/typescript');
const source = require('node:fs').readFileSync(0, 'utf8');
const file = ts.createSourceFile('input.js', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
const edits = [];
let network = false;
function visit(node) {
    if (ts.isFunctionDeclaration(node) && node.asteriskToken) {
        edits.push([node.getStart(file), node.asteriskToken.end, 'async function ']);
    }
    if (ts.isYieldExpression(node)) {
        if (!node.expression || !ts.isCallExpression(node.expression)) throw Error('unsupported yield');
        edits.push([node.getStart(file), node.asteriskToken?.end ?? node.getStart(file) + 5, 'await ']);
    }
    if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
        const method = node.expression.name.text;
        if (['player','leave','drop'].includes(method)) throw Error('multiplayer script needs review');
        if (method === 'chat') network = true;
    }
    ts.forEachChild(node, visit);
}
try {
    if (file.parseDiagnostics.length) throw Error('invalid input syntax');
    visit(file);
    let output = source;
    for (const [start,end,text] of edits.reverse()) output = output.slice(0,start) + text + output.slice(end);
    const body = (network ? '// @network lan\n' : '') + output;
    // Compiling the body catches invalid await/scope changes without invoking it.
    new (Object.getPrototypeOf(async function(){}).constructor)(body);
    process.stdout.write(body);
} catch (error) {
    process.stderr.write(error.message);
    process.exitCode = 1;
}
