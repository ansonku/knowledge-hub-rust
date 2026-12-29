"""在 Django 裡執行：產生 HTML 樣本和標準答案，讓 Rust 逐字比對。"""

import json
import random

from documents.models import ArticlePublication
from documents.public_html import readable_html
from documents.search import VisibleText

PIECES = """
<p> </p> <div class="a b" id=x> </div> <br/> <b> </b> <style> </style> <style media='x>'> <script> </script> <title> </title> <head> </head> <template>
</template> <textarea> </textarea> <a href="#x"> <a href='https://x.y/?a=1&b=2'> <a href="javascript:x"> </a> <svg viewBox="0_0_1_1"> </svg>
<path fill="url(#a)" d="M0"/> <path fill="url(x)"> <path fill="rgb(1,2,3)" stroke="red/*x*/"> <use href="#a"/> <use href="x"/> <linearGradient id=g>
</linearGradient> <foreignObject> </foreignObject> <!--x--> <!--> <!---> <!-- --!> <!doctype_html> <?php ?> <![CDATA[ ]]> </> </3> < <3 > & &amp; &lt &notit;
&#65; &#x1F600; &#0; &#128; &中; &copy=1 <a/ <p <td style='color:red;top:1px'> <span style="color:rgba(1,2,3,.5)!important;margin:0_auto"> <p/ > <xmp> </xmp>
<iframe> </iframe> <plaintext> <math> </math> <img src=x> <table> <tr> <td colspan=2> </table> <li> <h1> </h1> <pre> </pre> <hr> <p title="a>b"> <a b='c'd>
p{color:red} .a>b{fill:url(#x)} .a,#b{margin:0_-1px;x:y} :root{--a:1;--b:{x};color:red} a:hover{color:red} @media_x{p{color:red}} @import_"x"; p{color:red;;color:blue}
p{background:url(//x)} p{width:calc(1px_+_2px)} p{font:12px/1.5_"a\\"b"} { } ( ) [ ] ; : , ! !important ! color: display: width: 1e3 1e-3px 1.5% +1 -1 .5 5. 1e -- -->
<!-- - -a --b \\ \\41_ \\g #fff #1a # @ @x " ' "a" 'b' /* */ // | || |= ~ ~= * *= ^= $= = u+26 U+0-7F U+4?? url( url(#a) url("#a") URL('x') url(a_b) foo(
var(--x) rgb(1_2_3) 中文 é 🙂 \n \t \r\n \x0c \x00 \x0b . + ? a A 1 e E e-1 important auto \\\n
""".split()
PIECES = [p.replace("_", " ").replace("\\n", "\n").replace("\\t", "\t").replace("\\r", "\r").replace("\\x0c", "\x0c").replace("\\x00", "\0").replace("\\x0b", "\x0b") for p in PIECES] + [" "] * 12


def answer(source):
    text = VisibleText()
    text.feed(source)
    text.close()
    return {"source": source, "text": "".join(text.parts), "copy": readable_html(source)}


rng = random.Random(7)
cases = []
for index in range(12000):
    body = "".join(rng.choice(PIECES) for _ in range(rng.randint(1, 14)))
    if index % 3 == 1:
        body = f"<style>{body}</style>x"
    elif index % 3 == 2:
        body = '<p style="{0}">x</p><path fill="{0}"/>'.format(body.replace('"', "&quot;"))
    cases.append(answer(body))
for body in ArticlePublication.objects.filter(format="html").values_list("body", flat=True):
    cases.append(answer(body))
print("CASES" + json.dumps(cases))
