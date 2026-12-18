"""Build the two-page GSM8K report with uv run --with reportlab benchmark_pdf.py."""
import csv
from pathlib import Path
from reportlab.pdfgen.canvas import Canvas

base = Path(__file__).parent
with (base / 'neoism-vs-hermes-25.csv').open() as f:
    data = list(csv.reader(f))[1:]
c = Canvas(str(base / 'Neoism-vs-Hermes.pdf'), pagesize=(612,792))
c.setTitle('Neoism vs Hermes | 25 paired GSM8K questions')
navy, teal, orange, gray = '#122742', '#00695F', '#AB491C', '#465E72'

def text(x,y,s,size=11,color=navy,bold=False,right=False):
    c.setFillColor(color)
    c.setFont('Helvetica-Bold' if bold else 'Helvetica',size)
    (c.drawRightString if right else c.drawString)(x,792-y,str(s))

def box(x,y,w,h,color):
    c.setFillColor(color)
    c.rect(x,792-y-h,w,h,fill=1,stroke=0)

def frame(n,title):
    box(0,0,612,7,teal)
    text(40,42,'AGENT BENCHMARK    /    GSM8K',10,teal,True)
    text(572,42,'25 PAIRED QUESTIONS',10,gray,True,True)
    text(39,88,title,32,navy,True)
    box(40,744,532,1,'#CFDBE3')
    text(40,765,'Neoism 0.7.181    /    Hermes 0.23.3    /    Qwen2.5-3B-Instruct-4bit',9,gray)
    text(572,765,f'{n}    /    2',9,gray,True,True)

frame(1,'Neoism vs Hermes')
text(40,123,'Neoism answered 15 questions correctly to Hermes\' 12.',17,navy,True)
text(40,146,'It used 73.1% fewer total tokens, or 44.8% fewer after removing cached input.',13)
box(40,173,532,125,'#EFF5F7')
text(56,198,'TOTAL TOKENS   /   INPUT PLUS OUTPUT',10,gray,True)
for y,name,count,color in [(229,'Neoism',134699,teal),(266,'Hermes',500699,orange)]:
    text(56,y,name,12,color,True)
    box(135,y-13,330*count/500699,16,color)
    text(555,y,f'{count:,}',13,color,True,True)
for i,row in enumerate([('Metric','Neoism','Hermes'),('Accuracy','60%','48%'),('Model calls','55','52'),('Input tokens','130,043','493,941'),('Of which cached','24,318','300,845'),('Output tokens','4,656','6,758'),('Uncached input plus output','110,381','199,854'),('Total tokens per correct answer','8,980','41,725')]):
    y=332+24*i
    if not i%2: box(40,y-16,532,23,navy if not i else '#F2F6F8')
    for j,x in enumerate([52,411,556]):
        text(x,y,row[j],11,'#FFFFFF' if not i else navy,i in (0,7),j>0)
text(40,545,'Why the token counts differ',16,teal,True)
text(40,568,'Neoism made three more calls, but averaged 2,364 input tokens per call versus 9,499 for')
text(40,584,'Hermes. The difference in input accounted for more than 99% of the total token gap.')
text(40,600,'Hermes reused more cached input. Neither token measure is a dollar cost estimate.')
text(40,641,'What the result supports',16,teal,True)
text(40,664,'Both agents solved 10 questions. Neoism alone solved five, Hermes alone solved two,')
text(40,680,'and both missed eight. This small math sample does not establish a general accuracy lead.')
text(40,706,'Before choosing an agent for sales, test record updates and authorization checks with the')
text(40,722,'intended production model. This comparison did not measure those workflows.')
c.showPage()
frame(2,'Question-by-question results')
text(40,116,'Answer columns show the last number returned. Token totals include cached input.',11,gray)
for i,row in enumerate([None]+data):
    y=150+i*18
    if not i%2: box(40,y-13,532,18,navy if not i else '#EFF5F7')
    if not i:
        values=['ID','Expected','Neoism','Hermes','Neoism tokens','Hermes tokens']
    else:
        values=row[:4]+[f'{int(row[k])+int(row[k+4]):,}' for k in (6,7)]
    for j,(x,value) in enumerate(zip([65,140,227,315,438,560],values)):
        hit=i and j in (2,3) and value!='None' and float(value)==float(row[1])
        text(x,y,'N/A' if value=='None' else value,10,'#FFFFFF' if not i else teal if hit else navy,not i or hit,True)
text(40,625,'Bold green answers match the reference. N/A means no number was found.',10,teal,True)
text(40,656,'Method',14,navy,True)
text(40,676,'First 25 OpenAI GSM8K test questions, one completed run per agent per question. Fresh sessions,',10)
text(40,690,'alternating order, identical prompts, local MLX, temperature 0 and a 256-token limit per completion.',10)
text(40,704,'Tokens per correct answer include all calls on missed questions. Results combine two sessions of',10)
text(40,718,'testing (1-10 and 11-25). Source: OpenAI GSM8K test split. Scoring script: gsm_tokens.py.',10)
c.linkURL('https://github.com/openai/grade-school-math/blob/master/grade_school_math/data/test.jsonl',(40,70,560,85))
c.save()