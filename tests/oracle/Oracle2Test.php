<?php

declare(strict_types=1);

namespace ReynoTECH\Approvals\Tests\Feature;

// Generates tests/oracle/decisions.json: what the PHP package stores for decisions, items, votes, creations, forced requests
// and typed columns, for the scenarios of tests/oracle_decisions.rs. Run from a checkout of reynotech/laravel-approvals:
//   ORACLE_OUT=/path/to/tests/oracle/decisions.json vendor/bin/phpunit --bootstrap tests/bootstrap.php Oracle2Test.php

use Illuminate\Database\Capsule\Manager as Capsule;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\Relation;
use Illuminate\Database\Schema\Blueprint;
use ReynoTECH\Approvals\Concerns\ApprovesChanges;
use ReynoTECH\Approvals\Concerns\RequiresApprovalWhenChanges;
use ReynoTECH\Approvals\Contracts\Approvable;
use ReynoTECH\Approvals\Contracts\Approver;
use ReynoTECH\Approvals\Contracts\GatesCreation;
use ReynoTECH\Approvals\Models\Modification;
use ReynoTECH\Approvals\Tests\TestCase;
use Spatie\SchemalessAttributes\Casts\SchemalessAttributes;

abstract class OBase extends Model implements Approvable
{
    use RequiresApprovalWhenChanges;

    protected $table = 'clients';
    protected $guarded = ['id'];
    protected $casts = [
        'rules' => 'array', 'extra' => SchemalessAttributes::class, 'payload' => 'array', 'price' => 'decimal:2',
        'starts_at' => 'datetime', 'starts_on' => 'date', 'approval_pending' => 'boolean',
    ];
    public array $noTrackModification = ['notes'];
    public bool $gate = true;

    protected function requiresApprovalWhenTrait(array $modifications): bool
    {
        return $this->gate;
    }
}

class OClient extends OBase {}

class ONoWrite extends OBase
{
    public function __construct(array $attributes = [])
    {
        parent::__construct($attributes);
        $this->updateWhenApproved = false;
    }
}

class ODelApprove extends OBase
{
    public function __construct(array $attributes = [])
    {
        parent::__construct($attributes);
        $this->deleteWhenApproved = true;
    }
}

class ODelReject extends OBase
{
    public function __construct(array $attributes = [])
    {
        parent::__construct($attributes);
        $this->deleteWhenDisapproved = true;
    }
}

class OQuorum extends OBase
{
    protected function approversRequired(): int { return 2; }
    protected function disapproversRequired(): int { return 2; }
}

class ODeferred extends OBase implements GatesCreation
{
    public function requiresApprovalOnCreate(array $attributes): bool { return true; }
    public function approvalCreationMode(): string { return GatesCreation::DEFERRED; }
}

class ODraft extends OBase implements GatesCreation
{
    public function requiresApprovalOnCreate(array $attributes): bool { return true; }
    public function approvalCreationMode(): string { return GatesCreation::DRAFT; }
}

class OReport extends Model implements Approvable
{
    use RequiresApprovalWhenChanges;

    protected $table = 'reports';
    protected $guarded = ['id'];

    protected function approversRequired(): int { return 2; }

    protected function requiresApprovalWhenTrait(array $modifications): bool { return true; }

    protected function approvableItemGroups(array $dirtyKeys): array
    {
        return ['rules' => ['rules'], 'notes' => ['notes']];
    }
}

class ODocument extends Model implements Approvable
{
    use RequiresApprovalWhenChanges;

    protected $table = 'documents';
    protected $guarded = ['id'];
    protected $casts = ['settings' => 'array', 'tags' => 'array', 'scores' => 'array'];

    protected function requiresApprovalWhenTrait(array $modifications): bool { return true; }
}

class OReviewer extends Model implements Approver
{
    use ApprovesChanges;

    protected $table = 'reviewers';
    protected $guarded = ['id'];
}

class OGuest extends OReviewer
{
    protected function authorizedToApprove(Modification $modification): bool { return false; }
}

final class Oracle2Test extends TestCase
{
    private array $out = [];

    private const CLIENT_COLUMNS = ['name', 'status', 'billing_address', 'rules', 'extra', 'payload', 'notes', 'price', 'blob_value', 'approval_pending', 'starts_at', 'starts_on'];

    protected function setUp(): void
    {
        parent::setUp();

        $schema = Capsule::schema();
        $schema->create('clients', function (Blueprint $table) {
            $table->increments('id');
            $table->string('name');
            $table->string('status')->default('draft');
            $table->string('billing_address')->nullable();
            foreach (['rules', 'extra', 'payload'] as $column) {
                $table->text($column)->nullable();
            }
            $table->string('notes')->nullable();
            $table->decimal('price', 10, 2)->nullable();
            $table->binary('blob_value')->nullable();
            $table->boolean('approval_pending')->default(false);
            $table->dateTime('starts_at')->nullable();
            $table->date('starts_on')->nullable();
            $table->timestamps();
        });
        $schema->create('reports', function (Blueprint $table) {
            $table->increments('id');
            $table->string('name');
            $table->string('rules')->nullable();
            $table->string('notes')->nullable();
            $table->timestamps();
        });
        $schema->create('documents', function (Blueprint $table) {
            $table->increments('id');
            $table->string('name');
            foreach (['settings', 'tags', 'scores'] as $column) {
                $table->text($column)->nullable();
            }
            $table->timestamps();
        });
        $schema->create('reviewers', function (Blueprint $table) {
            $table->increments('id');
            $table->string('name');
            $table->timestamps();
        });

        Relation::morphMap([
            'client' => OClient::class, 'no_write' => ONoWrite::class, 'delete_on_approve' => ODelApprove::class,
            'delete_on_reject' => ODelReject::class, 'quorum' => OQuorum::class, 'deferred' => ODeferred::class,
            'draft' => ODraft::class, 'report' => OReport::class, 'document' => ODocument::class,
        ]);
    }

    protected function tearDown(): void
    {
        Relation::morphMap([], false);
        parent::tearDown();
    }

    private static function plain($value)
    {
        if (is_array($value)) {
            return $value === [] ? [] : array_map(fn ($v) => self::plain($v), $value);
        }

        return $value;
    }

    private function reviewers(): array
    {
        return [OReviewer::create(['name' => 'Rita']), OReviewer::create(['name' => 'Omar'])];
    }

    /** What is stored about a modification, its items and its votes, and the rows of the table. */
    private function observe(?Modification $modification, string $table = 'clients'): array
    {
        $fresh = $modification ? Modification::find($modification->id) : null;
        $rows = Capsule::table($table)->orderBy('id')->get()->map(function ($row) use ($table) {
            $row = (array) $row;
            $columns = match ($table) {
                'reports' => ['name', 'rules', 'notes'],
                'documents' => ['name', 'settings', 'tags', 'scores'],
                default => self::CLIENT_COLUMNS,
            };
            $out = [];
            foreach ($columns as $column) {
                $value = $row[$column] ?? null;
                if (in_array($column, ['rules', 'extra', 'payload', 'settings', 'tags', 'scores']) && $table !== 'reports' && $value !== null) {
                    $value = self::plain(json_decode($value, true));
                } elseif ($column === 'price' && $value !== null) {
                    $value = sprintf('%.2f', $value);
                } elseif ($column === 'blob_value' && $value !== null) {
                    $value = ['__base64' => base64_encode(is_resource($value) ? stream_get_contents($value) : $value)];
                } elseif ($column === 'starts_on' && $value !== null) {
                    $value = substr($value, 0, 10);
                } elseif ($column === 'approval_pending') {
                    $value = (bool) $value;
                }
                $out[$column] = $value;
            }

            return $out;
        })->all();

        $observation = ['rows' => $rows];

        if ($fresh) {
            $observation['modification'] = [
                'flow' => $fresh->flow, 'status' => $fresh->status, 'is_update' => (bool) $fresh->is_update,
                'active' => (bool) $fresh->active, 'is_modification' => (bool) $fresh->is_modification,
                'approvers_required' => $fresh->approvers_required, 'disapprovers_required' => $fresh->disapprovers_required,
                'md5' => $fresh->md5, 'modifications' => self::plain($fresh->modifications->toArray()),
                'meta' => $fresh->meta === null ? null : self::plain($fresh->meta->toArray()),
                'operation_id' => $fresh->operation_id, 'event_type' => $fresh->event_type,
                'context' => $fresh->context === null ? null : self::plain($fresh->context->toArray()),
                'modifiable_type' => $fresh->modifiable_type, 'linked' => $fresh->modifiable_id !== null,
                'has_occurred_at' => $fresh->occurred_at !== null,
            ];
            $observation['items'] = $fresh->items()->orderBy('id')->get()->map(fn ($i) => [
                'key' => $i->key, 'original' => self::plain($i->original->toArray()), 'proposed' => self::plain($i->proposed->toArray()),
                'status' => $i->status, 'approvers_required' => $i->approvers_required, 'disapprovers_required' => $i->disapprovers_required,
            ])->all();
            $vote = fn ($v) => ['reason' => $v->reason, 'item' => $v->modification_item_id === null ? null : $v->modification_item_id];
            $observation['approvals'] = $fresh->approvals()->get()->map($vote)->sortBy('reason')->values()->all();
            $observation['disapprovals'] = $fresh->disapprovals()->get()->map($vote)->sortBy('reason')->values()->all();
            // Item ids differ between runs: keep whether a vote belongs to an item.
            foreach (['approvals', 'disapprovals'] as $kind) {
                $observation[$kind] = array_map(fn ($v) => ['reason' => $v['reason'], 'item' => $v['item'] !== null], $observation[$kind]);
            }
        } else {
            $observation['modification'] = null;
        }

        return $observation;
    }

    private function scenario(string $name, callable $run): void
    {
        foreach (['clients', 'reports', 'reviewers', 'documents'] as $table) {
            Capsule::table($table)->delete();
        }
        Capsule::table('modifications')->delete();
        Capsule::table('modification_items')->delete();
        Capsule::table('approvals')->delete();
        Capsule::table('disapprovals')->delete();
        Capsule::statement('delete from sqlite_sequence');

        $this->out[$name] = $run();
    }

    private function held(Model $model, array $changes): Modification
    {
        $model->fill($changes)->save();

        return $model->getLastModification();
    }

    public function test_dump(): void
    {
        // ---- decisions on a single change
        $this->scenario('approve_single', function () {
            [$rita] = $this->reviewers();
            $client = OClient::create(['name' => 'Acme']);
            $m = $this->held($client, ['billing_address' => '1 Main St']);
            $before = $this->observe($m);
            $result = $rita->approve($m, 'looks right');

            return ['held' => $before, 'result' => $result, 'approved' => $this->observe($m)];
        });

        $this->scenario('disapprove_single', function () {
            [$rita] = $this->reviewers();
            $m = $this->held(OClient::create(['name' => 'Acme']), ['billing_address' => 'x']);
            $result = $rita->disapprove($m, 'no');

            return ['result' => $result, 'rejected' => $this->observe($m)];
        });

        $this->scenario('quorum_two_approvers', function () {
            [$rita, $omar] = $this->reviewers();
            $m = $this->held(OQuorum::find(OQuorum::create(['name' => 'q'])->id), ['notes' => 'x', 'status' => 'live']);
            $a = $rita->approve($m, 'first');
            $again = $rita->approve($m, 'another reason');
            $mid = $this->observe($m);
            $b = $omar->approve($m);

            return ['first' => $a, 'again' => $again, 'mid' => $mid, 'second' => $b, 'done' => $this->observe($m)];
        });

        $this->scenario('switch_vote', function () {
            [$rita] = $this->reviewers();
            $m = $this->held(OQuorum::find(OQuorum::create(['name' => 'q'])->id), ['status' => 'live']);
            $rita->disapprove($m, 'no');
            $one = $this->observe($m);
            $rita->approve($m, 'yes');

            return ['disapproved' => $one, 'switched' => $this->observe($m)];
        });

        $this->scenario('decided_takes_no_votes', function () {
            [$rita, $omar] = $this->reviewers();
            $m = $this->held(OClient::create(['name' => 'Acme']), ['billing_address' => 'x']);
            $rita->approve($m);

            return ['approve' => $omar->approve($m), 'disapprove' => $omar->disapprove($m), 'obs' => $this->observe($m)];
        });

        $this->scenario('rejection_is_final', function () {
            [$rita, $omar] = $this->reviewers();
            $m = $this->held(OClient::create(['name' => 'Acme']), ['billing_address' => 'x']);
            $rita->disapprove($m);

            return ['approve' => $omar->approve($m), 'obs' => $this->observe($m)];
        });

        $this->scenario('update_when_approved_false', function () {
            [$rita] = $this->reviewers();
            $m = $this->held(ONoWrite::create(['name' => 'n']), ['billing_address' => 'x']);
            $rita->approve($m);

            return $this->observe($m);
        });

        $this->scenario('delete_when_approved', function () {
            [$rita] = $this->reviewers();
            $m = $this->held(ODelApprove::create(['name' => 'n']), ['billing_address' => 'x']);
            $rita->approve($m);

            return $this->observe($m);
        });

        $this->scenario('delete_when_disapproved', function () {
            [$rita] = $this->reviewers();
            $m = $this->held(ODelReject::create(['name' => 'n']), ['billing_address' => 'x']);
            $rita->disapprove($m);

            return $this->observe($m);
        });

        $this->scenario('modifiable_deleted', function () {
            [$rita, $omar] = $this->reviewers();
            $client = OClient::create(['name' => 'n']);
            $m = $this->held($client, ['billing_address' => 'x']);
            $client->delete();
            $approve = $rita->approve($m);
            $mid = $this->observe($m);
            $reject = $omar->disapprove($m);

            return ['approve' => $approve, 'mid' => $mid, 'reject' => $reject, 'end' => $this->observe($m)];
        });

        $this->scenario('unauthorized', function () {
            $guest = OGuest::create(['name' => 'g']);
            $m = $this->held(OClient::create(['name' => 'n']), ['billing_address' => 'x']);

            return ['approve' => $guest->approve($m), 'disapprove' => $guest->disapprove($m), 'obs' => $this->observe($m)];
        });

        $this->scenario('direct_save_audit', function () {
            $client = OClient::create(['name' => 'Acme']);
            $client->gate = false;
            $client->name = 'Acme Inc';
            $client->save();

            return $this->observe($client->getLastModification());
        });

        $this->scenario('multi_column', function () {
            $client = OClient::create(['name' => 'Acme']);
            $client = OClient::find($client->id);
            $m = $this->held($client, ['status' => 'live', 'notes' => 'n', 'name' => 'Z', 'billing_address' => 'x', 'rules' => ['b' => 1, 'a' => 2]]);

            return $this->observe($m);
        });

        // ---- typed JSON columns: a struct, a list and a map
        $json = function (string $name, array $from, array $to) {
            $this->scenario($name, function () use ($from, $to) {
                [$rita] = $this->reviewers();
                $document = ODocument::find(ODocument::create(['name' => 'D'] + $from)->id);
                $m = $this->held($document, $to);
                $held = $this->observe($m, 'documents');
                $rita->approve($m);

                return ['held' => $held, 'approved' => $this->observe($m, 'documents')];
            });
        };
        $json('typed_struct_edit', ['settings' => ['theme' => 'dark', 'notifications' => true, 'link' => null]], ['settings' => ['theme' => 'light', 'notifications' => true, 'link' => null]]);
        $json('typed_struct_from_null', [], ['settings' => ['theme' => 'dark', 'notifications' => false, 'link' => 'http://x/y']]);
        $json('typed_struct_unicode', [], ['settings' => ['theme' => 'ñandú', 'notifications' => true, 'link' => 'https://a.b/c?d=e&f=g']]);
        $json('typed_list_append', ['tags' => ['a', 'b']], ['tags' => ['a', 'b', 'c']]);
        $json('typed_list_reorder', ['tags' => ['a', 'b']], ['tags' => ['b', 'a']]);
        $json('typed_list_empty', ['tags' => ['a']], ['tags' => []]);
        $json('typed_map_edit', ['scores' => ['x' => 1, 'y' => 2]], ['scores' => ['x' => 1, 'y' => 3, 'z' => 4]]);
        $json('typed_map_remove', ['scores' => ['x' => 1, 'y' => 2]], ['scores' => ['x' => 1]]);
        $json('typed_all_at_once', [], ['tags' => ['t'], 'scores' => ['k' => 1], 'settings' => ['theme' => 't', 'notifications' => true, 'link' => null]]);

        // ---- items
        $this->scenario('items_partial', function () {
            [$rita, $omar] = $this->reviewers();
            $report = OReport::create(['name' => 'R', 'rules' => 'r1', 'notes' => 'n1']);
            $m = $this->held($report, ['rules' => 'r2', 'notes' => 'n2']);
            $held = $this->observe($m, 'reports');
            $items = $m->items()->get()->keyBy('key');
            $rita->approveItem($items['rules']);
            $one = $this->observe($m, 'reports');
            $omar->approveItem($items['rules']->fresh());
            $rita->disapproveItem($items['notes']->fresh(), 'wrong');
            $late = $omar->approveItem($items['notes']->fresh());

            return ['held' => $held, 'one_vote' => $one, 'late' => $late, 'end' => $this->observe($m, 'reports')];
        });

        $this->scenario('items_global_approve', function () {
            [$rita, $omar] = $this->reviewers();
            $m = $this->held(OReport::create(['name' => 'R', 'rules' => 'r1', 'notes' => 'n1']), ['rules' => 'r2', 'notes' => 'n2']);
            $rita->approve($m);
            $mid = $this->observe($m, 'reports');
            $omar->approve($m);

            return ['mid' => $mid, 'end' => $this->observe($m, 'reports')];
        });

        $this->scenario('items_global_disapprove', function () {
            [$rita] = $this->reviewers();
            $m = $this->held(OReport::create(['name' => 'R', 'rules' => 'r1', 'notes' => 'n1']), ['rules' => 'r2', 'notes' => 'n2']);
            $rita->disapprove($m);

            return $this->observe($m, 'reports');
        });

        $this->scenario('items_ungrouped', function () {
            $m = $this->held(OReport::create(['name' => 'R', 'rules' => 'r1', 'notes' => 'n1']), ['rules' => 'r2', 'name' => 'Other']);

            return $this->observe($m, 'reports');
        });

        $this->scenario('items_forced', function () {
            $m = $this->held(OReport::create(['name' => 'R', 'rules' => 'r1', 'notes' => 'n1']), ['rules' => 'r2', 'notes' => 'n2']);
            $m->forceApprovalUpdate();

            return $this->observe($m, 'reports');
        });

        // ---- creations
        $this->scenario('deferred_approve', function () {
            [$rita] = $this->reviewers();
            $c = new ODeferred(['name' => 'N', 'status' => 'x', 'notes' => null, 'payload' => ['k' => 'v']]);
            $c->save();
            $m = $c->getLastModification();
            $held = $this->observe($m);
            $rita->approve($m);

            return ['held' => $held, 'approved' => $this->observe($m)];
        });

        $this->scenario('deferred_reject', function () {
            [$rita] = $this->reviewers();
            $c = new ODeferred(['name' => 'N']);
            $c->save();
            $m = $c->getLastModification();
            $rita->disapprove($m);

            return $this->observe($m);
        });

        $this->scenario('deferred_dedupe', function () {
            [$rita] = $this->reviewers();
            $a = new ODeferred(['name' => 'N', 'status' => 'x']);
            $a->save();
            $b = new ODeferred(['status' => 'x', 'name' => 'N']);
            $b->save();
            $same = $a->getLastModification()->id === $b->getLastModification()->id;
            $rita->approve($a->getLastModification());
            $c = new ODeferred(['name' => 'N', 'status' => 'x']);
            $c->save();

            return ['same_request' => $same, 'new_after_decided' => $c->getLastModification()->id !== $a->getLastModification()->id];
        });

        $this->scenario('deferred_force', function () {
            $c = new ODeferred(['name' => 'N']);
            $c->save();
            $m = $c->getLastModification();
            $m->forceApprovalCreate();

            return $this->observe($m);
        });

        $this->scenario('draft_approve', function () {
            [$rita] = $this->reviewers();
            $c = new ODraft(['name' => 'N', 'status' => 'x']);
            $c->save();
            $m = $c->getLastModification();
            $held = $this->observe($m);
            $rita->approve($m);

            return ['held' => $held, 'approved' => $this->observe($m)];
        });

        $this->scenario('draft_reject', function () {
            [$rita] = $this->reviewers();
            $c = new ODraft(['name' => 'N']);
            $c->save();
            $m = $c->getLastModification();
            $rita->disapprove($m);

            return $this->observe($m);
        });

        // ---- forced requests, meta, operation id, recorded events
        $this->scenario('force_approval_update', function () {
            $client = OClient::create(['name' => 'Acme']);
            $m = $this->held($client, ['billing_address' => 'x']);
            $m->forceApprovalUpdate();
            $again = $m->fresh();
            $again->forceApprovalUpdate();

            return $this->observe($m);
        });

        $this->scenario('meta_and_operation_id', function () {
            $client = OClient::create(['name' => 'Acme']);
            $client->withOperationId('op-1')->withModificationMeta(['ticket' => 42]);
            $client->billing_address = 'x';
            $client->save();
            $first = $client->getLastModification();
            $client->gate = false;
            $client->withModificationMeta('photo');
            $client->name = 'Acme Inc';
            $client->save();

            return ['held' => $this->observe($first), 'audit' => $this->observe($client->getLastModification())];
        });

        $this->scenario('force_modification_gated', function () {
            $client = OClient::create(['name' => 'Acme']);
            $client->forceModification()->withModificationMeta('photo')->save();
            $first = $client->getLastModification();
            $client->forceModification()->save();

            return ['first' => $this->observe($first), 'second_is_first' => $client->getLastModification()->id === $first->id];
        });

        $this->scenario('force_modification_direct', function () {
            $client = OClient::create(['name' => 'Acme']);
            $client->gate = false;
            $client->forceModification()->withModificationMeta('photo')->save();

            return $this->observe($client->getLastModification());
        });

        $this->scenario('record_modification', function () {
            $client = OClient::create(['name' => 'Acme']);
            $m = $client->recordModification('attachment_added', [['key' => 'attachments.contract', 'original' => null, 'proposed' => ['name' => 'c.pdf']]], ['ip' => '127.0.0.1'], 'op-9');

            return $this->observe($m);
        });

        $this->scenario('record_modification_binary', function () {
            $client = OClient::create(['name' => 'Acme']);
            $m = $client->recordModification('signature', [['key' => 'sig', 'proposed' => "\xFE\xFF"]]);

            return $this->observe($m);
        });

        // ---- typed columns
        $this->scenario('dates', function () {
            [$rita] = $this->reviewers();
            $client = OClient::create(['name' => 'D', 'starts_at' => '2025-01-02 03:04:05', 'starts_on' => '2025-01-02']);
            $m = $this->held($client, ['starts_at' => '2025-06-07 08:09:10', 'starts_on' => '2025-06-07']);
            $held = $this->observe($m);
            $rita->approve($m);

            return ['held' => $held, 'approved' => $this->observe($m)];
        });

        $this->scenario('decimal', function () {
            [$rita] = $this->reviewers();
            $client = OClient::create(['name' => 'D', 'price' => '10.50']);
            $m = $this->held($client, ['price' => '19.99']);
            $held = $this->observe($m);
            $rita->approve($m);

            return ['held' => $held, 'approved' => $this->observe($m)];
        });

        $this->scenario('binary', function () {
            [$rita] = $this->reviewers();
            $client = OClient::create(['name' => 'B']);
            $m = $this->held($client, ['blob_value' => "\xFF\xFE\x00\x01"]);
            $held = $this->observe($m);
            $rita->approve($m);

            return ['held' => $held, 'approved' => $this->observe($m)];
        });

        $this->scenario('text_binary', function () {
            [$rita] = $this->reviewers();
            $client = OClient::create(['name' => 'B']);
            $m = $this->held($client, ['blob_value' => 'plain text']);
            $rita->approve($m);

            return $this->observe($m);
        });

        $this->scenario('mergeable_concurrent', function () {
            [$rita] = $this->reviewers();
            $client = OClient::create(['name' => 'S', 'extra' => ['a' => 1, 'b' => 1]]);
            $m = $this->held($client, ['extra' => ['a' => 2, 'b' => 1]]);
            $other = OClient::find($client->id);
            $other->gate = false;
            $other->extra = ['a' => 1, 'b' => 9];
            $other->save();
            $rita->approve($m);

            return $this->observe($m);
        });

        $this->scenario('full_save', function () {
            [$rita] = $this->reviewers();
            $client = OClient::find(OClient::create(['name' => 'F', 'notes' => 'n'])->id);
            $client->withFullSaveModification();
            $client->billing_address = 'x';
            $client->save();
            $m = $client->getLastModification();
            $obs = $this->observe($m);
            // Timestamps are not comparable: keep only whether they are there.
            foreach (['created_at', 'updated_at', 'id'] as $stamp) {
                $obs['modification']['modifications'][$stamp] = isset($obs['modification']['modifications'][$stamp]);
            }
            $obs['modification']['md5'] = null;
            $other = OClient::find($client->id);
            $other->gate = false;
            $other->name = 'Renamed';
            $other->save();
            $rita->approve($m);
            $obs['approved'] = $this->observe($m)['rows'];

            return $obs;
        });

        file_put_contents(getenv('ORACLE_OUT'), json_encode($this->out, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_PRESERVE_ZERO_FRACTION));
        $this->assertTrue(true);
    }
}
