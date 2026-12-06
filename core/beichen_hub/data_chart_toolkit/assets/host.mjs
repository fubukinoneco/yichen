import fs from 'node:fs';
import {randomUUID} from 'node:crypto';

try {
  const bytes=fs.readFileSync(0);
  if(bytes.length>1024*1024)throw Error('input_limit');
  const payload=JSON.parse(bytes.toString('utf8'));
  let result;
  if(payload.operation==='design_stage'){
    const {dispatch}=await import('../../sequence_protocol/data_chart_design/ability.mjs');
    result=await dispatch(payload.request);
  }else if(payload.operation==='render'){
    const {renderChart}=await import('./toolkit.mjs');
    const receipt=await renderChart(payload.registration,{outDir:'outputs/render-'+randomUUID()});
    result={status:'completed',images:receipt.images??[{id:receipt.id,png:receipt.png,receipt:receipt.png.replace(/\.png$/,'.receipt.json')}],htmlDelivered:false};
  }else throw Error('unknown_operation');
  process.stdout.write(JSON.stringify(result));
}catch(error){
  process.stderr.write(JSON.stringify({code:error.code??'data_chart.failed',message:error.message,details:error.details??{}}));
  process.exitCode=1;
}
